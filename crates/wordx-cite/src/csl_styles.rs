use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

use crate::CiteError;
use crate::bib_sync::PreviewCiteStyle;
use crate::zotero_db::discover_zotero_styles_dir;

fn strip_verbatim_drive_prefix(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes.len() == 2 || bytes[2] == b'\\' || bytes[2] == b'/')
        {
            return rest;
        }
    }
    s
}

fn is_windows_drive_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_home_boundary(ch: Option<char>) -> bool {
    ch.is_none_or(|c| !c.is_alphanumeric() && c != '_')
}

fn match_windows_home_at(slice: &str, home_trimmed: &str) -> Option<usize> {
    let (prefix_len, rest) = if let Some(after) = slice.strip_prefix(r"\\?\") {
        (4, after)
    } else {
        (0, slice)
    };
    let mut r_chars = rest.char_indices();
    let mut h_chars = home_trimmed.chars();
    let mut matched_rest_end = 0;
    for hc in &mut h_chars {
        let (idx, rc) = r_chars.next()?;
        let eq = if (hc == '/' || hc == '\\') && (rc == '/' || rc == '\\') {
            true
        } else if hc.is_ascii() && rc.is_ascii() {
            hc.eq_ignore_ascii_case(&rc)
        } else {
            hc == rc || hc.to_lowercase().eq(rc.to_lowercase())
        };
        if !eq {
            return None;
        }
        matched_rest_end = idx + rc.len_utf8();
    }
    if !is_home_boundary(rest[matched_rest_end..].chars().next()) {
        return None;
    }
    Some(prefix_len + matched_rest_end)
}

pub(crate) fn redact_home_with(raw: &str, home: Option<&str>) -> String {
    let Some(home_raw) = home else {
        return raw.to_string();
    };
    let trimmed = strip_verbatim_drive_prefix(home_raw.trim()).trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return raw.to_string();
    }

    let windows_mode = is_windows_drive_path(trimmed) || trimmed.contains('\\');
    if !windows_mode {
        let mut out = String::with_capacity(raw.len());
        let mut pos = 0;
        while let Some(rel) = raw[pos..].find(trimmed) {
            let start = pos + rel;
            let end = start + trimmed.len();
            let prev_ok = is_home_boundary(raw[..start].chars().next_back());
            let next_ok = is_home_boundary(raw[end..].chars().next());
            if prev_ok && next_ok {
                out.push_str(&raw[pos..start]);
                out.push('~');
                pos = end;
            } else {
                let step = raw[start..].chars().next().map_or(1, char::len_utf8);
                out.push_str(&raw[pos..start + step]);
                pos = start + step;
            }
        }
        out.push_str(&raw[pos..]);
        return out;
    }

    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let prev_ok = is_home_boundary(raw[..i].chars().next_back());
        if prev_ok {
            if let Some(matched_len) = match_windows_home_at(&raw[i..], trimmed) {
                out.push('~');
                i += matched_len;
                continue;
            }
        }
        let ch = raw[i..].chars().next().expect("valid char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Redacts `$HOME` (or `%USERPROFILE%`) occurrences to `~` so CLI/JSON diagnostics
/// never leak personal user directory paths.
pub fn redact_home_path(raw: &str) -> String {
    let mut candidates: Vec<String> = ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(|var| std::env::var_os(var))
        .map(|val| val.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .collect();
    // Apply longer home prefixes first so a shorter prefix cannot mask a longer one.
    candidates.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = raw.to_string();
    for home in candidates {
        out = redact_home_with(&out, Some(&home));
    }
    out
}

/// Metadata parsed from a `.csl` file's `<style>` attributes and `<info>...</info>` header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CslStyleInfo {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_short: Option<String>,
    pub slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation_format: Option<String>,
    #[serde(default)]
    pub fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eissn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub independent_parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_locale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub installed: bool,
    #[serde(default)]
    pub builtin_aliases: Vec<String>,
}

/// Curated entry in the built-in academic journal alias catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalAlias {
    pub alias: String,
    pub slug: String,
    pub style_uri: String,
    pub title: String,
    pub default_locale: String,
    pub citation_format: String,
    pub preview_style: PreviewCiteStyle,
    #[serde(default)]
    pub aliases: Vec<String>,
}

/// Resolved target style metadata returned by `resolve_journal_style`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedJournalStyle {
    pub style_uri: String,
    pub slug: String,
    pub title: String,
    pub default_locale: String,
    pub citation_format: String,
    pub preview_style: PreviewCiteStyle,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_alias: Option<String>,
}

/// Report returned by `list_csl_styles`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StyleListReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub styles_dir: Option<String>,
    pub styles_dir_exists: bool,
    pub builtin_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_filter: Option<String>,
    pub installed_count: usize,
    pub builtin_count: usize,
    pub styles: Vec<CslStyleInfo>,
}

/// Report returned by `search_csl_styles`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StyleSearchReport {
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub styles_dir: Option<String>,
    pub total_matches: usize,
    pub matches: Vec<CslStyleInfo>,
}

/// Report returned by `install_csl_style`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StyleInstallReport {
    pub source_path: String,
    pub destination_path: String,
    pub styles_dir: String,
    pub dry_run: bool,
    pub overwrote_existing: bool,
    pub style: CslStyleInfo,
}

fn catalog_entry(
    alias: &str,
    slug: &str,
    title: &str,
    default_locale: &str,
    citation_format: &str,
    preview_style: PreviewCiteStyle,
    extra_aliases: &[&str],
) -> JournalAlias {
    JournalAlias {
        alias: alias.to_string(),
        slug: slug.to_string(),
        style_uri: format!("http://www.zotero.org/styles/{slug}"),
        title: title.to_string(),
        default_locale: default_locale.to_string(),
        citation_format: citation_format.to_string(),
        preview_style,
        aliases: extra_aliases.iter().map(|s| s.to_string()).collect(),
    }
}

/// Built-in curated academic journal alias catalog mapping common journal names
/// to official Zotero CSL style URIs, default locales, and offline preview modes.
pub fn builtin_journal_catalog() -> &'static [JournalAlias] {
    static CATALOG: OnceLock<Vec<JournalAlias>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        vec![
            catalog_entry(
                "nature",
                "nature",
                "Nature",
                "en-US",
                "numeric",
                PreviewCiteStyle::NatureNumeric,
                &["nature-communications", "ncomms", "nature-climate-change"],
            ),
            catalog_entry(
                "science",
                "science",
                "Science",
                "en-US",
                "numeric",
                PreviewCiteStyle::NatureNumeric,
                &["aaas-science", "science-advances"],
            ),
            catalog_entry(
                "pnas",
                "pnas",
                "Proceedings of the National Academy of Sciences",
                "en-US",
                "numeric",
                PreviewCiteStyle::NatureNumeric,
                &["proceedings-of-the-national-academy-of-sciences"],
            ),
            catalog_entry(
                "cell",
                "cell",
                "Cell",
                "en-US",
                "numeric",
                PreviewCiteStyle::NatureNumeric,
                &["cell-press"],
            ),
            catalog_entry(
                "lancet",
                "the-lancet",
                "The Lancet",
                "en-US",
                "numeric",
                PreviewCiteStyle::NatureNumeric,
                &["the-lancet"],
            ),
            catalog_entry(
                "agu",
                "american-geophysical-union",
                "American Geophysical Union",
                "en-US",
                "author-date",
                PreviewCiteStyle::AuthorYear,
                &["american-geophysical-union", "jgr"],
            ),
            catalog_entry(
                "ams",
                "american-meteorological-society",
                "American Meteorological Society",
                "en-US",
                "author-date",
                PreviewCiteStyle::AuthorYear,
                &["american-meteorological-society"],
            ),
            catalog_entry(
                "jclim",
                "journal-of-climate",
                "Journal of Climate",
                "en-US",
                "author-date",
                PreviewCiteStyle::AuthorYear,
                &["journal-of-climate"],
            ),
            catalog_entry(
                "grl",
                "geophysical-research-letters",
                "Geophysical Research Letters",
                "en-US",
                "author-date",
                PreviewCiteStyle::AuthorYear,
                &["geophysical-research-letters"],
            ),
            catalog_entry(
                "elsevier-harvard",
                "elsevier-harvard",
                "Elsevier - Harvard (with titles)",
                "en-US",
                "author-date",
                PreviewCiteStyle::AuthorYear,
                &["elsevier-with-titles"],
            ),
            catalog_entry(
                "elsevier-vancouver",
                "elsevier-vancouver",
                "Elsevier - Vancouver",
                "en-US",
                "numeric",
                PreviewCiteStyle::IeeeNumeric,
                &[],
            ),
            catalog_entry(
                "ieee",
                "ieee",
                "IEEE",
                "en-US",
                "numeric",
                PreviewCiteStyle::IeeeNumeric,
                &["ieee-numeric"],
            ),
            catalog_entry(
                "apa",
                "apa",
                "American Psychological Association 7th edition",
                "en-US",
                "author-date",
                PreviewCiteStyle::Apa7,
                &["apa-7th"],
            ),
            catalog_entry(
                "apa7",
                "apa",
                "American Psychological Association 7th edition",
                "en-US",
                "author-date",
                PreviewCiteStyle::Apa7,
                &["apa-7th-edition"],
            ),
            catalog_entry(
                "chicago",
                "chicago-author-date",
                "Chicago Manual of Style 17th edition (author-date)",
                "en-US",
                "author-date",
                PreviewCiteStyle::AuthorYear,
                &["chicago-author-date"],
            ),
            catalog_entry(
                "vancouver",
                "vancouver",
                "Vancouver",
                "en-US",
                "numeric",
                PreviewCiteStyle::IeeeNumeric,
                &[],
            ),
            catalog_entry(
                "gbt7714-numeric",
                "chinese-gb7714-2015-numeric",
                "China National Standard GB/T 7714-2015 (numeric, 中文)",
                "zh-CN",
                "numeric",
                PreviewCiteStyle::Gbt7714Numeric,
                &[
                    "gbt7714",
                    "chinese-gb7714-2015-numeric",
                    "gb-t-7714-numeric",
                ],
            ),
            catalog_entry(
                "gbt7714-author-year",
                "chinese-gb7714-2015-author-date",
                "China National Standard GB/T 7714-2015 (author-date, 中文)",
                "zh-CN",
                "author-date",
                PreviewCiteStyle::Gbt7714AuthorYear,
                &[
                    "chinese-gb7714-2015-author-date",
                    "gbt7714-author-date",
                    "gb-t-7714-author-date",
                ],
            ),
            catalog_entry(
                "springer-basic",
                "springer-basic-author-date",
                "Springer - Basic (author-date)",
                "en-US",
                "author-date",
                PreviewCiteStyle::AuthorYear,
                &["springer-basic-author-date"],
            ),
            catalog_entry(
                "acs",
                "american-chemical-society",
                "American Chemical Society",
                "en-US",
                "numeric",
                PreviewCiteStyle::NatureNumeric,
                &["american-chemical-society"],
            ),
        ]
    })
}

fn local_name(raw: &str) -> &str {
    match raw.rfind(':') {
        Some(pos) => &raw[pos + 1..],
        None => raw,
    }
}

fn slug_from_id_or_path(id: &str, file_path: Option<&Path>) -> String {
    if let Some(p) = file_path {
        if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
            let trimmed = stem.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    id.trim()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(id)
        .trim_end_matches(".csl")
        .trim()
        .to_string()
}

fn catalog_aliases_for(slug: &str, id_uri: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    let tail = slug_from_id_or_path(id_uri, None);
    for entry in builtin_journal_catalog() {
        if entry.slug.eq_ignore_ascii_case(slug)
            || entry.slug.eq_ignore_ascii_case(&tail)
            || entry.style_uri.eq_ignore_ascii_case(id_uri.trim())
        {
            out.insert(entry.alias.clone());
            for a in &entry.aliases {
                out.insert(a.clone());
            }
        }
    }
    out.into_iter().collect()
}

fn alias_to_csl_info(entry: &JournalAlias, installed: Option<&CslStyleInfo>) -> CslStyleInfo {
    if let Some(inst) = installed {
        return inst.clone();
    }
    let mut aliases = vec![entry.alias.clone()];
    aliases.extend(entry.aliases.iter().cloned());
    aliases.sort();
    aliases.dedup();
    CslStyleInfo {
        id: entry.style_uri.clone(),
        title: entry.title.clone(),
        title_short: None,
        slug: entry.slug.clone(),
        citation_format: Some(entry.citation_format.clone()),
        fields: Vec::new(),
        issn: None,
        eissn: None,
        independent_parent: None,
        default_locale: Some(entry.default_locale.clone()),
        style_class: Some("in-text".to_string()),
        path: None,
        installed: false,
        builtin_aliases: aliases,
    }
}

/// Streams ONLY `<style>` root attributes (`default-locale`, `class`) and `<info>...</info>`
/// metadata from `reader`, stopping immediately at `</info>` without allocating full CSL
/// `<citation>`/`<bibliography>` XML bodies.
pub fn parse_csl_style_header_from_reader<R: BufRead>(
    reader: R,
    file_path: Option<&Path>,
) -> Result<CslStyleInfo, CiteError> {
    let mut xml_reader = Reader::from_reader(reader);
    xml_reader.config_mut().trim_text(false);

    let mut seen_style_root = false;
    let mut seen_info = false;
    let mut in_info = false;
    let mut info_depth = 0usize;
    let mut active_tag: Option<String> = None;

    let mut default_locale: Option<String> = None;
    let mut style_class: Option<String> = None;
    let mut id = String::new();
    let mut title = String::new();
    let mut title_short: Option<String> = None;
    let mut citation_format: Option<String> = None;
    let mut fields: Vec<String> = Vec::new();
    let mut issn: Option<String> = None;
    let mut eissn: Option<String> = None;
    let mut independent_parent: Option<String> = None;
    let mut text_buf = String::new();

    let mut buf = Vec::new();
    loop {
        match xml_reader.read_event_into(&mut buf) {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let ln = local_name(e.name().as_ref()).to_string();
                if !seen_style_root {
                    if ln != "style" {
                        return Err(CiteError::BibParse(format!(
                            "invalid CSL file: expected <style> root element, got <{ln}>"
                        )));
                    }
                    seen_style_root = true;
                    for a in e.attributes().flatten() {
                        match local_name(a.key.as_ref()) {
                            "default-locale" => {
                                if let Ok(v) =
                                    a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                {
                                    let t = v.trim();
                                    if !t.is_empty() {
                                        default_locale = Some(t.to_string());
                                    }
                                }
                            }
                            "class" => {
                                if let Ok(v) =
                                    a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                {
                                    let t = v.trim();
                                    if !t.is_empty() {
                                        style_class = Some(t.to_string());
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                } else if !in_info && ln == "info" {
                    seen_info = true;
                    in_info = true;
                    info_depth = 1;
                } else if in_info {
                    info_depth += 1;
                    if info_depth == 2 {
                        match ln.as_str() {
                            "id" | "title" | "title-short" | "issn" | "eissn" => {
                                text_buf.clear();
                                active_tag = Some(ln);
                            }
                            "category" => {
                                for a in e.attributes().flatten() {
                                    match local_name(a.key.as_ref()) {
                                        "citation-format" => {
                                            if let Ok(v) = a.normalized_value(
                                                quick_xml::XmlVersion::Implicit1_0,
                                            ) {
                                                let t = v.trim();
                                                if !t.is_empty() {
                                                    citation_format = Some(t.to_string());
                                                }
                                            }
                                        }
                                        "field" => {
                                            if let Ok(v) = a.normalized_value(
                                                quick_xml::XmlVersion::Implicit1_0,
                                            ) {
                                                let t = v.trim();
                                                if !t.is_empty() && !fields.iter().any(|f| f == t) {
                                                    fields.push(t.to_string());
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            "link" => {
                                let mut rel_is_parent = false;
                                let mut href_val: Option<String> = None;
                                for a in e.attributes().flatten() {
                                    match local_name(a.key.as_ref()) {
                                        "rel" => {
                                            if let Ok(v) = a.normalized_value(
                                                quick_xml::XmlVersion::Implicit1_0,
                                            ) {
                                                rel_is_parent = v
                                                    .trim()
                                                    .eq_ignore_ascii_case("independent-parent");
                                            }
                                        }
                                        "href" => {
                                            if let Ok(v) = a.normalized_value(
                                                quick_xml::XmlVersion::Implicit1_0,
                                            ) {
                                                let t = v.trim();
                                                if !t.is_empty() {
                                                    href_val = Some(t.to_string());
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                if rel_is_parent && independent_parent.is_none() {
                                    independent_parent = href_val;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::Empty(ref e)) => {
                if in_info && info_depth == 1 {
                    match local_name(e.name().as_ref()) {
                        "category" => {
                            for a in e.attributes().flatten() {
                                match local_name(a.key.as_ref()) {
                                    "citation-format" => {
                                        if let Ok(v) =
                                            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                        {
                                            let t = v.trim();
                                            if !t.is_empty() {
                                                citation_format = Some(t.to_string());
                                            }
                                        }
                                    }
                                    "field" => {
                                        if let Ok(v) =
                                            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                        {
                                            let t = v.trim();
                                            if !t.is_empty() && !fields.iter().any(|f| f == t) {
                                                fields.push(t.to_string());
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        "link" => {
                            let mut rel_is_parent = false;
                            let mut href_val: Option<String> = None;
                            for a in e.attributes().flatten() {
                                match local_name(a.key.as_ref()) {
                                    "rel" => {
                                        if let Ok(v) =
                                            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                        {
                                            rel_is_parent =
                                                v.trim().eq_ignore_ascii_case("independent-parent");
                                        }
                                    }
                                    "href" => {
                                        if let Ok(v) =
                                            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                        {
                                            let t = v.trim();
                                            if !t.is_empty() {
                                                href_val = Some(t.to_string());
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            if rel_is_parent && independent_parent.is_none() {
                                independent_parent = href_val;
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::Text(ref e)) => {
                if active_tag.is_some() {
                    text_buf.push_str(&e.xml10_content());
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                if active_tag.is_some() {
                    if let Ok(t) = wordx_span::decode_general_ref(e) {
                        text_buf.push_str(&t);
                    }
                }
            }
            Ok(Event::CData(ref e)) => {
                if active_tag.is_some() {
                    text_buf.push_str(e.as_ref());
                }
            }
            Ok(Event::End(ref e)) => {
                let qname = e.name();
                let ln = local_name(qname.as_ref());
                if in_info {
                    if let Some(ref tag) = active_tag {
                        if info_depth == 2 && tag.as_str() == ln {
                            let val = text_buf.trim();
                            if !val.is_empty() {
                                match ln {
                                    "id" if id.is_empty() => id = val.to_string(),
                                    "title" if title.is_empty() => title = val.to_string(),
                                    "title-short" if title_short.is_none() => {
                                        title_short = Some(val.to_string());
                                    }
                                    "issn" if issn.is_none() => issn = Some(val.to_string()),
                                    "eissn" if eissn.is_none() => eissn = Some(val.to_string()),
                                    _ => {}
                                }
                            }
                            active_tag = None;
                            text_buf.clear();
                        }
                    }
                    info_depth = info_depth.saturating_sub(1);
                    if info_depth == 0 || ln == "info" {
                        // Early-exit immediately at </info> without scanning <citation>/<bibliography>.
                        break;
                    }
                }
            }
            Err(e) => {
                return Err(CiteError::BibParse(format!(
                    "malformed CSL XML header: {e}"
                )));
            }
            _ => {}
        }
        buf.clear();
    }

    if !seen_style_root {
        return Err(CiteError::BibParse(
            "invalid CSL file: missing <style> root element".to_string(),
        ));
    }
    if !seen_info {
        return Err(CiteError::BibParse(
            "invalid CSL file: missing <info> metadata element".to_string(),
        ));
    }
    if id.is_empty() {
        return Err(CiteError::BibParse(
            "invalid CSL file: missing non-empty <info><id>".to_string(),
        ));
    }
    if title.is_empty() {
        return Err(CiteError::BibParse(
            "invalid CSL file: missing non-empty <info><title>".to_string(),
        ));
    }

    let slug = slug_from_id_or_path(&id, file_path);
    let builtin_aliases = catalog_aliases_for(&slug, &id);
    let redacted_path = file_path.map(|p| redact_home_path(&p.display().to_string()));

    Ok(CslStyleInfo {
        id,
        title,
        title_short,
        slug,
        citation_format,
        fields,
        issn,
        eissn,
        independent_parent,
        default_locale,
        style_class,
        path: redacted_path,
        installed: file_path.is_some(),
        builtin_aliases,
    })
}

/// Parses a CSL style header directly from an XML string.
pub fn parse_csl_style_header(
    xml: &str,
    file_path: Option<&Path>,
) -> Result<CslStyleInfo, CiteError> {
    parse_csl_style_header_from_reader(Cursor::new(xml.as_bytes()), file_path)
}

/// Streams and parses the `<info>` header of a `.csl` file on disk.
pub fn parse_csl_style_file(path: &Path) -> Result<CslStyleInfo, CiteError> {
    let f = File::open(path)?;
    parse_csl_style_header_from_reader(BufReader::new(f), Some(path))
}

/// Scans `styles_dir/*.csl`, streaming only `<style>`/`<info>` headers and skipping invalid files.
pub fn scan_installed_csl_styles(styles_dir: &Path) -> Result<Vec<CslStyleInfo>, CiteError> {
    if !styles_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(styles_dir)? {
        let entry = entry?;
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("csl"))
        {
            paths.push(p);
        }
    }
    paths.sort();

    let mut out = Vec::new();
    for p in paths {
        if let Ok(info) = parse_csl_style_file(&p) {
            out.push(info);
        }
    }
    out.sort_by(|a, b| a.slug.to_lowercase().cmp(&b.slug.to_lowercase()));
    Ok(out)
}

fn find_installed_match<'a>(
    installed: &'a [CslStyleInfo],
    alias_entry: &JournalAlias,
) -> Option<&'a CslStyleInfo> {
    installed.iter().find(|s| {
        s.slug.eq_ignore_ascii_case(&alias_entry.slug)
            || s.id.eq_ignore_ascii_case(&alias_entry.style_uri)
            || s.slug.eq_ignore_ascii_case(&alias_entry.alias)
            || alias_entry
                .aliases
                .iter()
                .any(|a| s.slug.eq_ignore_ascii_case(a))
    })
}

/// Lists installed local `.csl` styles (or built-in curated catalog entries when
/// `builtin_only` is true), optionally filtered by `citation-format` (`numeric`,
/// `author-date`, `note`, `label`, `author`).
pub fn list_csl_styles(
    styles_dir: Option<&Path>,
    format_filter: Option<&str>,
    builtin_only: bool,
) -> Result<StyleListReport, CiteError> {
    let resolved_dir = discover_zotero_styles_dir(styles_dir, None);
    let dir_exists = resolved_dir.as_ref().is_some_and(|d| d.is_dir());
    let installed = match resolved_dir.as_deref() {
        Some(d) if d.is_dir() => scan_installed_csl_styles(d)?,
        _ => Vec::new(),
    };
    let installed_count = installed.len();
    let catalog = builtin_journal_catalog();
    let fmt_norm = format_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    let mut styles: Vec<CslStyleInfo> = if builtin_only {
        catalog
            .iter()
            .map(|e| alias_to_csl_info(e, find_installed_match(&installed, e)))
            .collect()
    } else {
        installed
    };

    if let Some(ref fmt) = fmt_norm {
        styles.retain(|s| {
            s.citation_format
                .as_deref()
                .is_some_and(|cf| cf.eq_ignore_ascii_case(fmt))
        });
    }

    Ok(StyleListReport {
        styles_dir: resolved_dir.map(|d| redact_home_path(&d.display().to_string())),
        styles_dir_exists: dir_exists,
        builtin_only,
        format_filter: fmt_norm,
        installed_count,
        builtin_count: catalog.len(),
        styles,
    })
}

/// Searches both installed `.csl` styles and the built-in journal alias catalog.
pub fn search_csl_styles(
    query: &str,
    styles_dir: Option<&Path>,
) -> Result<StyleSearchReport, CiteError> {
    let q = query.trim();
    if q.is_empty() {
        return Err(CiteError::BibParse("empty style search query".to_string()));
    }
    let q_low = q.to_ascii_lowercase();
    let resolved_dir = discover_zotero_styles_dir(styles_dir, None);
    let installed = match resolved_dir.as_deref() {
        Some(d) if d.is_dir() => scan_installed_csl_styles(d)?,
        _ => Vec::new(),
    };

    let mut seen_keys: BTreeSet<String> = BTreeSet::new();
    let mut matches: Vec<CslStyleInfo> = Vec::new();

    for s in &installed {
        let hit = s.slug.to_ascii_lowercase().contains(&q_low)
            || s.title.to_ascii_lowercase().contains(&q_low)
            || s.id.to_ascii_lowercase().contains(&q_low)
            || s.title_short
                .as_deref()
                .is_some_and(|ts| ts.to_ascii_lowercase().contains(&q_low))
            || s.builtin_aliases
                .iter()
                .any(|a| a.to_ascii_lowercase().contains(&q_low))
            || s.fields
                .iter()
                .any(|f| f.to_ascii_lowercase().contains(&q_low));
        if hit && seen_keys.insert(s.slug.to_ascii_lowercase()) {
            matches.push(s.clone());
        }
    }

    for entry in builtin_journal_catalog() {
        let hit = entry.alias.to_ascii_lowercase().contains(&q_low)
            || entry.slug.to_ascii_lowercase().contains(&q_low)
            || entry.title.to_ascii_lowercase().contains(&q_low)
            || entry.style_uri.to_ascii_lowercase().contains(&q_low)
            || entry
                .aliases
                .iter()
                .any(|a| a.to_ascii_lowercase().contains(&q_low));
        if hit {
            let inst = find_installed_match(&installed, entry);
            let item = alias_to_csl_info(entry, inst);
            if seen_keys.insert(item.slug.to_ascii_lowercase()) {
                matches.push(item);
            }
        }
    }

    Ok(StyleSearchReport {
        query: q.to_string(),
        styles_dir: resolved_dir.map(|d| redact_home_path(&d.display().to_string())),
        total_matches: matches.len(),
        matches,
    })
}

fn infer_preview_style(
    slug: &str,
    citation_format: Option<&str>,
    default_locale: Option<&str>,
) -> PreviewCiteStyle {
    let low = slug.to_ascii_lowercase();
    let is_zh = default_locale.is_some_and(|l| l.to_ascii_lowercase().starts_with("zh"))
        || low.contains("gb7714")
        || low.contains("gbt7714")
        || low.contains("gb-t-7714");
    let is_numeric = citation_format.is_some_and(|f| f.eq_ignore_ascii_case("numeric"))
        || (citation_format.is_none() && (low.contains("numeric") || low.contains("number")));

    if is_zh {
        return if is_numeric {
            PreviewCiteStyle::Gbt7714Numeric
        } else {
            PreviewCiteStyle::Gbt7714AuthorYear
        };
    }
    if low.contains("ieee") || low.contains("vancouver") {
        return PreviewCiteStyle::IeeeNumeric;
    }
    if low == "apa" || low.starts_with("apa-") || low == "apa7" {
        return PreviewCiteStyle::Apa7;
    }
    if is_numeric {
        PreviewCiteStyle::NatureNumeric
    } else {
        PreviewCiteStyle::AuthorYear
    }
}

/// Resolves a style alias (e.g. `nature`, `gbt7714-numeric`, `jclim`), Zotero URI,
/// installed slug, or local `.csl` file path into canonical metadata for `switch-style`
/// and `cite styles info`.
pub fn resolve_journal_style(
    style_or_file: &str,
    styles_dir: Option<&Path>,
) -> Result<ResolvedJournalStyle, CiteError> {
    let raw = style_or_file.trim();
    if raw.is_empty() {
        return Err(CiteError::BibParse("empty style identifier".to_string()));
    }

    let direct_path = Path::new(raw);
    if direct_path.is_file() {
        let info = parse_csl_style_file(direct_path)?;
        let preview = infer_preview_style(
            &info.slug,
            info.citation_format.as_deref(),
            info.default_locale.as_deref(),
        );
        return Ok(ResolvedJournalStyle {
            style_uri: info.id,
            slug: info.slug,
            title: info.title,
            default_locale: info.default_locale.unwrap_or_else(|| "en-US".to_string()),
            citation_format: info
                .citation_format
                .unwrap_or_else(|| "author-date".to_string()),
            preview_style: preview,
            installed: true,
            installed_path: info.path,
            matched_alias: None,
        });
    }

    let resolved_dir = discover_zotero_styles_dir(styles_dir, None);
    let installed = match resolved_dir.as_deref() {
        Some(d) if d.is_dir() => scan_installed_csl_styles(d)?,
        _ => Vec::new(),
    };

    let low = raw.to_ascii_lowercase();
    for entry in builtin_journal_catalog() {
        let matches_alias = entry.alias.eq_ignore_ascii_case(&low)
            || entry.slug.eq_ignore_ascii_case(&low)
            || entry.style_uri.eq_ignore_ascii_case(&low)
            || entry.aliases.iter().any(|a| a.eq_ignore_ascii_case(&low));
        if matches_alias {
            let inst = find_installed_match(&installed, entry);
            return Ok(ResolvedJournalStyle {
                style_uri: inst
                    .map(|s| s.id.clone())
                    .unwrap_or_else(|| entry.style_uri.clone()),
                slug: inst
                    .map(|s| s.slug.clone())
                    .unwrap_or_else(|| entry.slug.clone()),
                title: inst
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| entry.title.clone()),
                default_locale: inst
                    .and_then(|s| s.default_locale.clone())
                    .unwrap_or_else(|| entry.default_locale.clone()),
                citation_format: inst
                    .and_then(|s| s.citation_format.clone())
                    .unwrap_or_else(|| entry.citation_format.clone()),
                preview_style: entry.preview_style,
                installed: inst.is_some(),
                installed_path: inst.and_then(|s| s.path.clone()),
                matched_alias: Some(entry.alias.clone()),
            });
        }
    }

    if let Some(inst) = installed.iter().find(|s| {
        s.slug.eq_ignore_ascii_case(&low)
            || s.id.eq_ignore_ascii_case(&low)
            || s.title.eq_ignore_ascii_case(&low)
    }) {
        let preview = infer_preview_style(
            &inst.slug,
            inst.citation_format.as_deref(),
            inst.default_locale.as_deref(),
        );
        return Ok(ResolvedJournalStyle {
            style_uri: inst.id.clone(),
            slug: inst.slug.clone(),
            title: inst.title.clone(),
            default_locale: inst
                .default_locale
                .clone()
                .unwrap_or_else(|| "en-US".to_string()),
            citation_format: inst
                .citation_format
                .clone()
                .unwrap_or_else(|| "author-date".to_string()),
            preview_style: preview,
            installed: true,
            installed_path: inst.path.clone(),
            matched_alias: None,
        });
    }

    if low.starts_with("http://") || low.starts_with("https://") {
        let slug = slug_from_id_or_path(raw, None);
        let slug_low = slug.to_ascii_lowercase();
        let default_locale = if slug_low.contains("gb7714")
            || slug_low.contains("gbt7714")
            || slug_low.contains("gb-t-7714")
        {
            "zh-CN".to_string()
        } else {
            "en-US".to_string()
        };
        let preview = infer_preview_style(&slug, None, Some(&default_locale));
        let citation_format = match preview {
            PreviewCiteStyle::NatureNumeric
            | PreviewCiteStyle::Gbt7714Numeric
            | PreviewCiteStyle::IeeeNumeric => "numeric".to_string(),
            PreviewCiteStyle::AuthorYear
            | PreviewCiteStyle::Gbt7714AuthorYear
            | PreviewCiteStyle::Apa7 => "author-date".to_string(),
        };
        return Ok(ResolvedJournalStyle {
            style_uri: raw.to_string(),
            slug: slug.clone(),
            title: slug,
            default_locale,
            citation_format,
            preview_style: preview,
            installed: false,
            installed_path: None,
            matched_alias: None,
        });
    }

    Err(CiteError::BibParse(format!(
        "unknown CSL style '{raw}' (not found in local styles dir or built-in journal catalog)"
    )))
}

/// Retrieves full `CslStyleInfo` for an installed slug, local `.csl` path, URI, or catalog alias.
pub fn get_csl_style_info(
    style_or_file: &str,
    styles_dir: Option<&Path>,
) -> Result<CslStyleInfo, CiteError> {
    let raw = style_or_file.trim();
    if raw.is_empty() {
        return Err(CiteError::BibParse("empty style identifier".to_string()));
    }
    let direct = Path::new(raw);
    if direct.is_file() {
        return parse_csl_style_file(direct);
    }

    let resolved_dir = discover_zotero_styles_dir(styles_dir, None);
    let installed = match resolved_dir.as_deref() {
        Some(d) if d.is_dir() => scan_installed_csl_styles(d)?,
        _ => Vec::new(),
    };

    let low = raw.to_ascii_lowercase();
    for entry in builtin_journal_catalog() {
        if entry.alias.eq_ignore_ascii_case(&low)
            || entry.slug.eq_ignore_ascii_case(&low)
            || entry.style_uri.eq_ignore_ascii_case(&low)
            || entry.aliases.iter().any(|a| a.eq_ignore_ascii_case(&low))
        {
            return Ok(alias_to_csl_info(
                entry,
                find_installed_match(&installed, entry),
            ));
        }
    }

    if let Some(inst) = installed.into_iter().find(|s| {
        s.slug.eq_ignore_ascii_case(&low)
            || s.id.eq_ignore_ascii_case(&low)
            || s.title.eq_ignore_ascii_case(&low)
    }) {
        return Ok(inst);
    }

    Err(CiteError::BibParse(format!(
        "style '{raw}' not found in local styles dir or built-in journal catalog"
    )))
}

fn validate_safe_csl_slug(raw_slug: &str) -> Result<String, CiteError> {
    let clean = raw_slug.trim().trim_end_matches(".csl");
    if clean.is_empty()
        || clean == "."
        || clean == ".."
        || clean.contains('/')
        || clean.contains('\\')
        || clean.contains("..")
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(CiteError::BibParse(format!(
            "unsafe CSL style slug '{raw_slug}' (must contain only ASCII letters, digits, '-', '_', or '.')"
        )));
    }
    Ok(clean.to_string())
}

/// Validates a local `.csl` file's XML header (`<style>` + `<info>` + non-empty `<id>`/`<title>`)
/// and atomically installs it into `<styles_dir>/<slug>.csl`.
pub fn install_csl_style(
    csl_file: &Path,
    styles_dir: Option<&Path>,
    dry_run: bool,
) -> Result<StyleInstallReport, CiteError> {
    if !csl_file.is_file() {
        return Err(CiteError::BibParse(format!(
            "CSL file does not exist: {}",
            redact_home_path(&csl_file.display().to_string())
        )));
    }
    let mut style = parse_csl_style_file(csl_file)?;
    let slug = validate_safe_csl_slug(&slug_from_id_or_path(&style.id, Some(csl_file)))?;
    style.slug = slug.clone();

    let dest_dir = discover_zotero_styles_dir(styles_dir, None).ok_or_else(|| {
        CiteError::BibParse(
            "unable to determine Zotero styles directory; pass --styles-dir explicitly".to_string(),
        )
    })?;
    let dest_path = dest_dir.join(format!("{slug}.csl"));
    let overwrote_existing = dest_path.exists();

    if !dry_run {
        fs::create_dir_all(&dest_dir)?;
        let bytes = fs::read(csl_file)?;
        let tmp_name = format!(".{slug}.{}.tmp.csl", std::process::id());
        let tmp_path = dest_dir.join(tmp_name);
        {
            let mut f = File::create(&tmp_path)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
        }
        if let Err(err) = fs::rename(&tmp_path, &dest_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }
    }

    let dest_redacted = redact_home_path(&dest_path.display().to_string());
    style.path = Some(dest_redacted.clone());
    style.installed = !dry_run || overwrote_existing;

    Ok(StyleInstallReport {
        source_path: redact_home_path(&csl_file.display().to_string()),
        destination_path: dest_redacted,
        styles_dir: redact_home_path(&dest_dir.display().to_string()),
        dry_run,
        overwrote_existing,
        style,
    })
}

/// Converts a built-in catalog slice into `BTreeMap<slug, JournalAlias>` when external
/// callers need quick lookup by slug.
pub fn builtin_catalog_by_slug() -> BTreeMap<&'static str, &'static JournalAlias> {
    builtin_journal_catalog()
        .iter()
        .map(|e| (e.slug.as_str(), e))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("wordx_csl_{tag}_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn streaming_info_parser_stops_at_close_info_without_scanning_body() {
        // Malformed XML deliberately follows </info>; streaming parser MUST stop at </info> cleanly.
        let xml = concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="zh-CN">"#,
            r#"<info>"#,
            r#"<title>China National Standard GB/T 7714-2015 (numeric, 中文)</title>"#,
            r#"<title-short>GB/T 7714-2015</title-short>"#,
            r#"<id>http://www.zotero.org/styles/chinese-gb7714-2015-numeric</id>"#,
            r#"<link rel="independent-parent" href="http://www.zotero.org/styles/chinese-gb7714-2015-numeric"/>"#,
            r#"<category citation-format="numeric"/>"#,
            r#"<category field="generic-base"/>"#,
            r#"<issn>1000-0001</issn>"#,
            r#"<eissn>2000-0002</eissn>"#,
            r#"</info>"#,
            r#"<citation><unclosed_tag_after_info>"#,
        );
        let info = parse_csl_style_header(xml, None).unwrap();
        assert_eq!(
            info.id,
            "http://www.zotero.org/styles/chinese-gb7714-2015-numeric"
        );
        assert_eq!(info.slug, "chinese-gb7714-2015-numeric");
        assert_eq!(info.title_short.as_deref(), Some("GB/T 7714-2015"));
        assert_eq!(info.citation_format.as_deref(), Some("numeric"));
        assert_eq!(info.default_locale.as_deref(), Some("zh-CN"));
        assert_eq!(info.style_class.as_deref(), Some("in-text"));
        assert_eq!(info.issn.as_deref(), Some("1000-0001"));
        assert_eq!(info.eissn.as_deref(), Some("2000-0002"));
        assert_eq!(info.fields, vec!["generic-base".to_string()]);
        assert!(
            info.builtin_aliases
                .contains(&"gbt7714-numeric".to_string())
        );
    }

    #[test]
    fn alias_catalog_resolves_required_academic_journals() {
        let r_nat = resolve_journal_style("nature", None).unwrap();
        assert_eq!(r_nat.style_uri, "http://www.zotero.org/styles/nature");
        assert_eq!(r_nat.preview_style, PreviewCiteStyle::NatureNumeric);
        assert_eq!(r_nat.citation_format, "numeric");

        let r_gb = resolve_journal_style("gbt7714-numeric", None).unwrap();
        assert_eq!(
            r_gb.style_uri,
            "http://www.zotero.org/styles/chinese-gb7714-2015-numeric"
        );
        assert_eq!(r_gb.default_locale, "zh-CN");
        assert_eq!(r_gb.preview_style, PreviewCiteStyle::Gbt7714Numeric);

        let r_jclim = resolve_journal_style("jclim", None).unwrap();
        assert_eq!(
            r_jclim.style_uri,
            "http://www.zotero.org/styles/journal-of-climate"
        );
        assert_eq!(r_jclim.preview_style, PreviewCiteStyle::AuthorYear);

        assert!(builtin_catalog_by_slug().contains_key("american-geophysical-union"));
    }

    #[test]
    fn scan_search_info_install_and_home_redaction_work() {
        let dir = temp_test_dir("ops");
        let src_dir = dir.join("incoming");
        let styles_dir = dir.join("zotero_styles");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&styles_dir).unwrap();

        let nature_csl = src_dir.join("nature.csl");
        fs::write(
            &nature_csl,
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-GB">"#,
                r#"<info><title>Nature</title><id>http://www.zotero.org/styles/nature</id><category citation-format="numeric"/><category field="science"/></info>"#,
                r#"<citation><layout/></citation></style>"#,
            ),
        )
        .unwrap();

        let jclim_csl = styles_dir.join("journal-of-climate.csl");
        fs::write(
            &jclim_csl,
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">"#,
                r#"<info><title>Journal of Climate</title><id>http://www.zotero.org/styles/journal-of-climate</id><category citation-format="author-date"/><category field="physics"/></info>"#,
                r#"<citation><layout/></citation></style>"#,
            ),
        )
        .unwrap();

        let bad_csl = src_dir.join("broken.csl");
        fs::write(
            &bad_csl,
            "<style><info><id>missing-title</id></info></style>",
        )
        .unwrap();
        assert!(install_csl_style(&bad_csl, Some(&styles_dir), false).is_err());

        // Dry-run install does not write
        let dry = install_csl_style(&nature_csl, Some(&styles_dir), true).unwrap();
        assert!(dry.dry_run);
        assert!(!styles_dir.join("nature.csl").exists());

        // Real install writes atomically
        let real = install_csl_style(&nature_csl, Some(&styles_dir), false).unwrap();
        assert!(!real.dry_run);
        assert!(styles_dir.join("nature.csl").is_file());

        // List with format filter vs builtin-only
        let num_only = list_csl_styles(Some(&styles_dir), Some("numeric"), false).unwrap();
        assert_eq!(num_only.installed_count, 2);
        assert_eq!(num_only.styles.len(), 1);
        assert_eq!(num_only.styles[0].slug, "nature");

        let builtins = list_csl_styles(Some(&styles_dir), None, true).unwrap();
        assert_eq!(builtins.styles.len(), 20);
        assert!(
            builtins
                .styles
                .iter()
                .any(|s| s.slug == "nature" && s.installed)
        );

        let search_res = search_csl_styles("climate", Some(&styles_dir)).unwrap();
        assert!(
            search_res
                .matches
                .iter()
                .any(|m| m.slug == "journal-of-climate" && m.installed)
        );

        let info_j = get_csl_style_info("jclim", Some(&styles_dir)).unwrap();
        assert!(info_j.installed);
        assert_eq!(info_j.citation_format.as_deref(), Some("author-date"));

        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim_end_matches(['/', '\\']);
            if !trimmed.is_empty() {
                let sample = format!("{trimmed}/Zotero/styles/nature.csl");
                let redacted = redact_home_path(&sample);
                assert_eq!(redacted, "~/Zotero/styles/nature.csl");
                assert!(!redacted.contains(trimmed));
            }
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn redact_home_handles_windows_verbatim_and_mixed_case_synthetic_paths() {
        assert_eq!(
            redact_home_with(r"\\?\D:\Home\Alice\docs\paper.docx", Some(r"D:\Home\Alice")),
            r"~\docs\paper.docx"
        );
        assert_eq!(
            redact_home_with(r"d:\home\ALICE\docs\paper.docx", Some(r"D:\Home\Alice")),
            r"~\docs\paper.docx"
        );
        assert_eq!(
            redact_home_with(r"\\?\c:\work\Bob\paper.docx", Some(r"\\?\C:\Work\bob\")),
            r"~\paper.docx"
        );
        assert_eq!(
            redact_home_with("D:/Home/Alice/docs/paper.docx", Some(r"D:\Home\Alice")),
            "~/docs/paper.docx"
        );
        assert_eq!(
            redact_home_with(
                r"failed at '\\?\d:\HOME\alice\doc.docx'",
                Some(r"D:\Home\Alice")
            ),
            r"failed at '~\doc.docx'"
        );
        assert_eq!(
            redact_home_with(r"D:\Home\Alice2\paper.docx", Some(r"D:\Home\Alice")),
            r"D:\Home\Alice2\paper.docx"
        );
        assert_eq!(
            redact_home_with("/home/Alice/doc.docx", Some("/home/alice")),
            "/home/Alice/doc.docx"
        );
    }
}
