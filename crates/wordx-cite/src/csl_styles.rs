use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wordx_span::xml_local_name;

use crate::CiteError;
use crate::bib_sync::PreviewCiteStyle;
use crate::zotero_db::{candidate_csl_styles_dirs, discover_zotero_styles_dir};

const MAX_REMOTE_CSL_BYTES: usize = 2 * 1024 * 1024;
const MAX_REMOTE_INDEX_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_ZOTERO_REPO_URL: &str = "https://www.zotero.org/styles/{slug}";
const DEFAULT_ZOTERO_INDEX_URL: &str = "https://www.zotero.org/styles-files/styles.json";
const DEFAULT_CSL_CN_REPO_URL: &str =
    "https://raw.githubusercontent.com/zotero-chinese/styles/main/src/{slug}/{slug}.csl";
const DEFAULT_CSL_CN_INDEX_URL: &str =
    "https://api.github.com/repos/zotero-chinese/styles/contents/src";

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
    while let Some(ch) = raw[i..].chars().next() {
        let prev_ok = is_home_boundary(raw[..i].chars().next_back());
        if prev_ok && let Some(matched_len) = match_windows_home_at(&raw[i..], trimmed) {
            out.push('~');
            i += matched_len;
            continue;
        }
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
        .filter_map(std::env::var_os)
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

/// Report returned by `remove_csl_style`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StyleRemoveReport {
    pub slug: String,
    pub removed_path: String,
    pub styles_dir: String,
    pub dry_run: bool,
    pub existed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<CslStyleInfo>,
}

/// Configured remote CSL source endpoints (`[csl_sources.<name>]` in `config.toml`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CslSourceOverride {
    pub repo_url: Option<String>,
    pub index_url: Option<String>,
}

/// Options for `fetch_csl_style`.
#[derive(Debug, Clone, Default)]
pub struct CslFetchOptions {
    pub source: Option<String>,
    pub repo_url: Option<String>,
    pub allow_http: bool,
    pub dry_run: bool,
    pub configured_sources: BTreeMap<String, CslSourceOverride>,
}

/// Report returned by `fetch_csl_style`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StyleFetchReport {
    pub query: String,
    pub source: String,
    pub fetched_url: String,
    pub destination_path: String,
    pub styles_dir: String,
    pub dry_run: bool,
    pub overwrote_existing: bool,
    pub style: CslStyleInfo,
}

/// Options for `search_remote_csl_styles`.
#[derive(Debug, Clone, Default)]
pub struct CslRemoteSearchOptions {
    pub source: Option<String>,
    pub index_url: Option<String>,
    pub allow_http: bool,
    pub limit: usize,
    pub configured_sources: BTreeMap<String, CslSourceOverride>,
}

/// Single entry returned by `search_remote_csl_styles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteCslStyleEntry {
    pub slug: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation_format: Option<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_path: Option<String>,
}

/// Report returned by `search_remote_csl_styles`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteStyleSearchReport {
    pub query: String,
    pub source: String,
    pub index_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub styles_dir: Option<String>,
    pub total_index_entries: usize,
    pub total_matches: usize,
    pub matches: Vec<RemoteCslStyleEntry>,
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
                &["apa7", "apa-7th", "apa-7th-edition"],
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
                    "china-national-standard-gb-t-7714-2015-numeric",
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
                    "china-national-standard-gb-t-7714-2015-author-date",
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

pub(crate) fn slug_from_id_or_path(id: &str, file_path: Option<&Path>) -> String {
    if let Some(p) = file_path
        && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
    {
        let trimmed = stem.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let no_frag = id.split('#').next().unwrap_or(id);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);
    let tail = no_query
        .trim()
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(no_query)
        .trim();
    tail.strip_suffix(".csl")
        .or_else(|| tail.strip_suffix(".CSL"))
        .unwrap_or(tail)
        .trim()
        .to_string()
}

fn eq_unicode_ci(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

fn catalog_aliases_for(slug: &str, id_uri: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    let tail = slug_from_id_or_path(id_uri, None);
    for entry in builtin_journal_catalog() {
        let matches = eq_unicode_ci(&entry.slug, slug)
            || eq_unicode_ci(&entry.slug, &tail)
            || eq_unicode_ci(&entry.style_uri, id_uri.trim())
            || entry
                .aliases
                .iter()
                .any(|a| eq_unicode_ci(a, slug) || eq_unicode_ci(a, &tail));
        if matches {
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
                let ln = xml_local_name(e.name().as_ref()).to_string();
                if !seen_style_root {
                    if ln != "style" {
                        return Err(CiteError::BibParse(format!(
                            "invalid CSL file: expected <style> root element, got <{ln}>"
                        )));
                    }
                    seen_style_root = true;
                    for a in e.attributes().flatten() {
                        match xml_local_name(a.key.as_ref()) {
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
                                    match xml_local_name(a.key.as_ref()) {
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
                                    match xml_local_name(a.key.as_ref()) {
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
                    match xml_local_name(e.name().as_ref()) {
                        "category" => {
                            for a in e.attributes().flatten() {
                                match xml_local_name(a.key.as_ref()) {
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
                                match xml_local_name(a.key.as_ref()) {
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
                if active_tag.is_some()
                    && let Ok(t) = wordx_span::decode_general_ref(e)
                {
                    text_buf.push_str(&t);
                }
            }
            Ok(Event::CData(ref e)) => {
                if active_tag.is_some() {
                    text_buf.push_str(e.as_ref());
                }
            }
            Ok(Event::End(ref e)) => {
                let qname = e.name();
                let ln = xml_local_name(qname.as_ref());
                if in_info {
                    if let Some(ref tag) = active_tag
                        && info_depth == 2
                        && tag.as_str() == ln
                    {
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
    let expanded = crate::zotero_db::expand_tilde(path);
    let f = File::open(&expanded)?;
    parse_csl_style_header_from_reader(BufReader::new(f), Some(&expanded))
}

/// Scans `styles_dir/*.csl`, streaming only `<style>`/`<info>` headers and skipping invalid files.
pub fn scan_installed_csl_styles(styles_dir: &Path) -> Result<Vec<CslStyleInfo>, CiteError> {
    let expanded_dir = crate::zotero_db::expand_tilde(styles_dir);
    if !expanded_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(&expanded_dir)? {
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

fn scan_installed_csl_styles_in_dirs(dirs: &[PathBuf]) -> Result<Vec<CslStyleInfo>, CiteError> {
    let mut seen_slugs = BTreeSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        let expanded_dir = crate::zotero_db::expand_tilde(dir);
        if !expanded_dir.is_dir() {
            continue;
        }
        for info in scan_installed_csl_styles(&expanded_dir)? {
            if seen_slugs.insert(info.slug.to_lowercase()) {
                out.push(info);
            }
        }
    }
    out.sort_by(|a, b| a.slug.to_lowercase().cmp(&b.slug.to_lowercase()));
    Ok(out)
}

fn find_installed_match<'a>(
    installed: &'a [CslStyleInfo],
    alias_entry: &JournalAlias,
) -> Option<&'a CslStyleInfo> {
    installed
        .iter()
        .find(|s| {
            eq_unicode_ci(&s.slug, &alias_entry.slug)
                || eq_unicode_ci(&s.id, &alias_entry.style_uri)
        })
        .or_else(|| {
            installed.iter().find(|s| {
                eq_unicode_ci(&s.slug, &alias_entry.alias)
                    || alias_entry
                        .aliases
                        .iter()
                        .any(|a| eq_unicode_ci(&s.slug, a))
            })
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
    let candidate_dirs = candidate_csl_styles_dirs(styles_dir, None);
    let dir_exists = candidate_dirs.iter().any(|d| d.is_dir());
    let installed = scan_installed_csl_styles_in_dirs(&candidate_dirs)?;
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
    let q_low = q.to_lowercase();
    let resolved_dir = discover_zotero_styles_dir(styles_dir, None);
    let candidate_dirs = candidate_csl_styles_dirs(styles_dir, None);
    let installed = scan_installed_csl_styles_in_dirs(&candidate_dirs)?;

    let mut seen_keys: BTreeSet<String> = BTreeSet::new();
    let mut matches: Vec<CslStyleInfo> = Vec::new();

    for s in &installed {
        let slug_low = s.slug.to_lowercase();
        let hit = slug_low.contains(&q_low)
            || s.title.to_lowercase().contains(&q_low)
            || s.id.to_lowercase().contains(&q_low)
            || s.title_short
                .as_deref()
                .is_some_and(|ts| ts.to_lowercase().contains(&q_low))
            || s.builtin_aliases
                .iter()
                .any(|a| a.to_lowercase().contains(&q_low))
            || s.fields.iter().any(|f| f.to_lowercase().contains(&q_low));
        if hit && seen_keys.insert(slug_low) {
            matches.push(s.clone());
        }
    }

    for entry in builtin_journal_catalog() {
        let hit = entry.alias.to_lowercase().contains(&q_low)
            || entry.slug.to_lowercase().contains(&q_low)
            || entry.title.to_lowercase().contains(&q_low)
            || entry.style_uri.to_lowercase().contains(&q_low)
            || entry
                .aliases
                .iter()
                .any(|a| a.to_lowercase().contains(&q_low));
        if hit {
            let inst = find_installed_match(&installed, entry);
            let item = alias_to_csl_info(entry, inst);
            if seen_keys.insert(item.slug.to_lowercase()) {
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

pub(crate) fn infer_preview_style(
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

/// Resolves a local `.csl` file path directly into canonical metadata.
pub fn resolve_journal_style_from_file(path: &Path) -> Result<ResolvedJournalStyle, CiteError> {
    let info = parse_csl_style_file(path)?;
    let preview = infer_preview_style(
        &info.slug,
        info.citation_format.as_deref(),
        info.default_locale.as_deref(),
    );
    Ok(ResolvedJournalStyle {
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
    })
}

/// Resolves a style alias (e.g. `nature`, `gbt7714-numeric`, `jclim`), Zotero URI,
/// installed slug, or local `.csl` file path into canonical metadata for `switch-style`
/// and `cite styles info`.
pub fn resolve_journal_style(
    style_or_file: &str,
    styles_dir: Option<&Path>,
) -> Result<ResolvedJournalStyle, CiteError> {
    resolve_journal_style_with_home(style_or_file, styles_dir, None, true)
}

/// Resolves a style alias, installed slug in `styles_dir`, or Zotero style URI without
/// probing `style_or_uri` as a direct filesystem path against the process working directory.
pub fn resolve_journal_style_slug_or_uri(
    style_or_uri: &str,
    styles_dir: Option<&Path>,
) -> Result<ResolvedJournalStyle, CiteError> {
    resolve_journal_style_with_home(style_or_uri, styles_dir, None, false)
}

fn resolve_journal_style_with_home(
    style_or_file: &str,
    styles_dir: Option<&Path>,
    home_override: Option<&Path>,
    allow_direct_file: bool,
) -> Result<ResolvedJournalStyle, CiteError> {
    let raw = style_or_file.trim();
    if raw.is_empty() {
        return Err(CiteError::BibParse("empty style identifier".to_string()));
    }

    if allow_direct_file {
        let direct_path = match home_override {
            Some(h) => crate::zotero_db::expand_tilde_with_home(Path::new(raw), Some(h)),
            None => crate::zotero_db::expand_tilde(Path::new(raw)),
        };
        if direct_path.is_file() {
            return resolve_journal_style_from_file(&direct_path);
        }
    }

    let candidate_dirs = candidate_csl_styles_dirs(styles_dir, None);
    let installed = scan_installed_csl_styles_in_dirs(&candidate_dirs)?;

    let low = raw.to_lowercase();
    for entry in builtin_journal_catalog() {
        let matches_alias = entry.alias.to_lowercase() == low
            || entry.slug.to_lowercase() == low
            || entry.style_uri.to_lowercase() == low
            || entry.aliases.iter().any(|a| a.to_lowercase() == low);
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
        s.slug.to_lowercase() == low || s.id.to_lowercase() == low || s.title.to_lowercase() == low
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
        let slug_low = slug.to_lowercase();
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
    get_csl_style_info_with_home(style_or_file, styles_dir, None, true)
}

/// Retrieves full `CslStyleInfo` for an installed slug in `styles_dir`, URI, or catalog alias
/// without probing `style_or_uri` as a direct filesystem path against the process working directory.
pub fn get_csl_style_info_slug_or_uri(
    style_or_uri: &str,
    styles_dir: Option<&Path>,
) -> Result<CslStyleInfo, CiteError> {
    get_csl_style_info_with_home(style_or_uri, styles_dir, None, false)
}

fn get_csl_style_info_with_home(
    style_or_file: &str,
    styles_dir: Option<&Path>,
    home_override: Option<&Path>,
    allow_direct_file: bool,
) -> Result<CslStyleInfo, CiteError> {
    let raw = style_or_file.trim();
    if raw.is_empty() {
        return Err(CiteError::BibParse("empty style identifier".to_string()));
    }
    if allow_direct_file {
        let direct = match home_override {
            Some(h) => crate::zotero_db::expand_tilde_with_home(Path::new(raw), Some(h)),
            None => crate::zotero_db::expand_tilde(Path::new(raw)),
        };
        if direct.is_file() {
            return parse_csl_style_file(&direct);
        }
    }

    let candidate_dirs = candidate_csl_styles_dirs(styles_dir, None);
    let installed = scan_installed_csl_styles_in_dirs(&candidate_dirs)?;

    let low = raw.to_lowercase();
    for entry in builtin_journal_catalog() {
        if entry.alias.to_lowercase() == low
            || entry.slug.to_lowercase() == low
            || entry.style_uri.to_lowercase() == low
            || entry.aliases.iter().any(|a| a.to_lowercase() == low)
        {
            return Ok(alias_to_csl_info(
                entry,
                find_installed_match(&installed, entry),
            ));
        }
    }

    if let Some(inst) = installed.into_iter().find(|s| {
        s.slug.to_lowercase() == low || s.id.to_lowercase() == low || s.title.to_lowercase() == low
    }) {
        return Ok(inst);
    }

    Err(CiteError::BibParse(format!(
        "style '{raw}' not found in local styles dir or built-in journal catalog"
    )))
}

pub(crate) fn validate_safe_csl_slug(raw_slug: &str) -> Result<String, CiteError> {
    let trimmed = raw_slug.trim();
    let clean = trimmed
        .strip_suffix(".csl")
        .or_else(|| trimmed.strip_suffix(".CSL"))
        .unwrap_or(trimmed);
    if clean.is_empty()
        || clean == "."
        || clean == ".."
        || clean.starts_with('.')
        || clean.contains('/')
        || clean.contains('\\')
        || clean.contains("..")
        || clean
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return Err(CiteError::BibParse(format!(
            "unsafe CSL style slug '{raw_slug}' (cannot be empty, '.', '..', start with '.', or contain path separators or control/reserved characters)"
        )));
    }
    Ok(clean.to_string())
}

fn write_csl_bytes_atomic(
    bytes: &[u8],
    dest_dir: &Path,
    slug: &str,
    dry_run: bool,
    no_overwrite: bool,
) -> Result<(PathBuf, bool), CiteError> {
    let dest_path = dest_dir.join(format!("{slug}.csl"));
    let overwrote_existing = dest_path.exists() || fs::symlink_metadata(&dest_path).is_ok();

    if !dry_run {
        if no_overwrite && overwrote_existing {
            return Err(CiteError::BibParse(format!(
                "access denied: output '{}' already exists (--no-overwrite / overwrite=false prevents overwriting)",
                redact_home_path(&dest_path.display().to_string())
            )));
        }
        fs::create_dir_all(dest_dir)?;
        let tmp_name = format!(".{slug}.{}.tmp.csl", std::process::id());
        let tmp_path = dest_dir.join(tmp_name);
        {
            let mut f = File::create(&tmp_path)?;
            f.write_all(bytes)?;
            f.sync_all()?;
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "same-directory atomic POSIX rename after temp .csl write + sync_all()"
        )]
        let rename_res = fs::rename(&tmp_path, &dest_path);
        if let Err(err) = rename_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }
    }

    Ok((dest_path, overwrote_existing))
}

/// Validates a local `.csl` file's XML header (`<style>` + `<info>` + non-empty `<id>`/`<title>`)
/// and atomically installs it into `<styles_dir>/<slug>.csl`.
pub fn install_csl_style(
    csl_file: &Path,
    styles_dir: Option<&Path>,
    dry_run: bool,
) -> Result<StyleInstallReport, CiteError> {
    install_csl_style_with_home(csl_file, styles_dir, dry_run, None)
}

fn install_csl_style_with_home(
    csl_file: &Path,
    styles_dir: Option<&Path>,
    dry_run: bool,
    home_override: Option<&Path>,
) -> Result<StyleInstallReport, CiteError> {
    let csl_file = match home_override {
        Some(h) => crate::zotero_db::expand_tilde_with_home(csl_file, Some(h)),
        None => crate::zotero_db::expand_tilde(csl_file),
    };
    if !csl_file.is_file() {
        return Err(CiteError::BibParse(format!(
            "CSL file does not exist: {}",
            redact_home_path(&csl_file.display().to_string())
        )));
    }
    let mut style = parse_csl_style_file(&csl_file)?;
    let slug = validate_safe_csl_slug(&slug_from_id_or_path(&style.id, Some(&csl_file)))?;
    style.slug = slug.clone();

    let dest_dir = discover_zotero_styles_dir(styles_dir, None).ok_or_else(|| {
        CiteError::BibParse(
            "unable to determine Zotero styles directory; pass --styles-dir explicitly".to_string(),
        )
    })?;
    let bytes = fs::read(&csl_file)?;
    let (dest_path, overwrote_existing) =
        write_csl_bytes_atomic(&bytes, &dest_dir, &slug, dry_run, false)?;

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

/// Safely removes an installed `.csl` style by slug (or catalog alias) from the local styles
/// directory, enforcing `validate_safe_csl_slug` and canonical parent containment.
pub fn remove_csl_style(
    slug_or_name: &str,
    styles_dir: Option<&Path>,
    dry_run: bool,
) -> Result<StyleRemoveReport, CiteError> {
    let requested_slug = validate_safe_csl_slug(slug_or_name)?;
    let candidate_dirs = candidate_csl_styles_dirs(styles_dir, None);
    if candidate_dirs.is_empty() {
        return Err(CiteError::BibParse(
            "unable to determine CSL styles directory; pass --styles-dir explicitly".to_string(),
        ));
    }

    let mut matched: Option<(PathBuf, String, PathBuf)> = None;
    for dir in &candidate_dirs {
        let direct_target = dir.join(format!("{requested_slug}.csl"));
        if fs::symlink_metadata(&direct_target).is_ok() {
            matched = Some((dir.clone(), requested_slug.clone(), direct_target));
            break;
        }
    }

    if matched.is_none() {
        for entry in builtin_journal_catalog() {
            let matches_alias = eq_unicode_ci(&entry.alias, &requested_slug)
                || entry
                    .aliases
                    .iter()
                    .any(|a| eq_unicode_ci(a, &requested_slug));
            if !matches_alias {
                continue;
            }
            let installed = scan_installed_csl_styles_in_dirs(&candidate_dirs)?;
            if let Some(inst) = find_installed_match(&installed, entry) {
                let safe_inst_slug = validate_safe_csl_slug(&inst.slug)?;
                for dir in &candidate_dirs {
                    let target = dir.join(format!("{safe_inst_slug}.csl"));
                    if fs::symlink_metadata(&target).is_ok() {
                        matched = Some((dir.clone(), safe_inst_slug, target));
                        break;
                    }
                }
            }
            if matched.is_some() {
                break;
            }
        }
    }

    let (dest_dir, slug, target_path) = matched.ok_or_else(|| {
        let primary_dir = candidate_dirs
            .first()
            .map(|d| redact_home_path(&d.display().to_string()))
            .unwrap_or_else(|| "unknown".to_string());
        CiteError::BibParse(format!(
            "CSL style '{requested_slug}' is not installed in {primary_dir}"
        ))
    })?;

    let canon_dir = fs::canonicalize(&dest_dir)?;
    let canon_target = fs::canonicalize(&target_path).map_err(|err| {
        CiteError::BibParse(format!(
            "cannot resolve CSL target '{}' inside styles directory: {err}",
            redact_home_path(&target_path.display().to_string())
        ))
    })?;

    if !canon_target.starts_with(&canon_dir)
        || canon_target.parent() != Some(canon_dir.as_path())
        || !canon_target.is_file()
    {
        return Err(CiteError::BibParse(format!(
            "unsafe CSL removal target outside styles directory: {}",
            redact_home_path(&target_path.display().to_string())
        )));
    }

    let style_info = parse_csl_style_file(&canon_target).ok();
    if !dry_run {
        fs::remove_file(&target_path)?;
    }

    Ok(StyleRemoveReport {
        slug,
        removed_path: redact_home_path(&target_path.display().to_string()),
        styles_dir: redact_home_path(&dest_dir.display().to_string()),
        dry_run,
        existed: true,
        style: style_info,
    })
}

const MAX_REMOTE_REDIRS: usize = 5;

#[cfg(test)]
thread_local! {
    static ALLOW_LOOPBACK_IN_TESTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn is_loopback_allowed_in_test() -> bool {
    #[cfg(test)]
    {
        ALLOW_LOOPBACK_IN_TESTS.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        false
    }
}

#[derive(Debug, Clone)]
struct ParsedRemoteUrl {
    normalized_url: String,
    is_https: bool,
    host_for_dns: String,
    port: u16,
    literal_ip: Option<IpAddr>,
}

fn is_public_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    let is_cgnat = o[0] == 100 && (o[1] & 0b1100_0000) == 64;
    let is_this_net = o[0] == 0;
    let is_ietf_proto = o[0] == 192 && o[1] == 0 && o[2] == 0;
    let is_benchmark = o[0] == 198 && (o[1] == 18 || o[1] == 19);
    let is_reserved = o[0] >= 240;
    !(v4.is_unspecified()
        || is_this_net
        || v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_multicast()
        || v4.is_broadcast()
        || v4.is_documentation()
        || is_cgnat
        || is_ietf_proto
        || is_benchmark
        || is_reserved)
}

fn is_public_ipv6(v6: Ipv6Addr) -> bool {
    if v6.to_ipv4_mapped().is_some() {
        return false;
    }
    let seg = v6.segments();
    // Reject unspecified (::), loopback (::1), and deprecated IPv4-compatible (::a.b.c.d).
    if seg[..6] == [0, 0, 0, 0, 0, 0] {
        return false;
    }
    if v6.is_unspecified()
        || v6.is_loopback()
        || v6.is_multicast()
        || v6.is_unique_local()
        || v6.is_unicast_link_local()
    {
        return false;
    }
    // Require global unicast 2000::/3 (rejects site-local fec0::/10, NAT64 64:ff9b::/96, discard 100::/64, etc.).
    if (seg[0] & 0xe000) != 0x2000 {
        return false;
    }
    // Reject documentation (2001:db8::/32, 3fff::/20), Teredo (2001::/32), benchmarking (2001:2::/48).
    if (seg[0] == 0x2001 && (seg[1] == 0x0db8 || seg[1] == 0 || (seg[1] == 2 && seg[2] == 0)))
        || (seg[0] == 0x3fff && (seg[1] & 0xf000) == 0)
    {
        return false;
    }
    // Reject 6to4 (2002::/16) wrapping non-public IPv4.
    if seg[0] == 0x2002 {
        let embedded = Ipv4Addr::new(
            (seg[1] >> 8) as u8,
            (seg[1] & 0xff) as u8,
            (seg[2] >> 8) as u8,
            (seg[2] & 0xff) as u8,
        );
        return is_public_ipv4(embedded);
    }
    true
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_ip_allowed(ip: IpAddr, allow_loopback_test: bool) -> bool {
    if is_public_ip(ip) {
        return true;
    }
    allow_loopback_test && ip.is_loopback()
}

fn is_disallowed_hostname(host_norm: &str) -> bool {
    let low = host_norm.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "localhost"
            | "localhost.localdomain"
            | "ip6-localhost"
            | "ip6-loopback"
            | "broadcasthost"
            | "local"
            | "internal"
            | "localdomain"
            | "home.arpa"
            | "metadata"
            | "metadata.google.internal"
    ) || low.ends_with(".localhost")
        || low.ends_with(".localhost.localdomain")
        || low.ends_with(".local")
        || low.ends_with(".internal")
        || low.ends_with(".localdomain")
        || low.ends_with(".home.arpa")
}

fn is_obfuscated_numeric_ipv4(host_norm: &str) -> bool {
    let labels: Vec<&str> = host_norm.split('.').collect();
    if labels.is_empty() || labels.len() > 4 {
        return false;
    }
    labels.iter().all(|label| {
        !label.is_empty()
            && (label.bytes().all(|b| b.is_ascii_digit())
                || ((label.starts_with("0x") || label.starts_with("0X"))
                    && label.len() > 2
                    && label[2..].bytes().all(|b| b.is_ascii_hexdigit())))
    })
}

fn parse_valid_port(port_str: &str, raw_url: &str) -> Result<u16, CiteError> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CiteError::BibParse(format!(
            "invalid port in remote CSL URL '{raw_url}'"
        )));
    }
    port_str
        .parse::<u16>()
        .ok()
        .filter(|&p| p >= 1)
        .ok_or_else(|| CiteError::BibParse(format!("invalid port in remote CSL URL '{raw_url}'")))
}

fn parse_and_validate_remote_url(
    raw_url: &str,
    allow_http: bool,
    allow_loopback_test: bool,
) -> Result<ParsedRemoteUrl, CiteError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(CiteError::BibParse("empty remote CSL URL".to_string()));
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(CiteError::BibParse(format!(
            "invalid whitespace or control character in remote URL '{trimmed}'"
        )));
    }
    let (is_https, scheme_str, after_scheme, default_port) = if trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        (true, "https://", &trimmed[8..], 443u16)
    } else if trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        if !allow_http {
            return Err(CiteError::BibParse(format!(
                "refusing insecure http:// URL '{trimmed}' without --allow-http"
            )));
        }
        (false, "http://", &trimmed[7..], 80u16)
    } else {
        return Err(CiteError::BibParse(format!(
            "unsupported remote URL scheme in '{trimmed}' (expected https:// or http:// with --allow-http)"
        )));
    };

    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let tail = &after_scheme[authority_end..];
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority.contains('%')
    {
        return Err(CiteError::BibParse(format!(
            "invalid authority in remote CSL URL '{trimmed}'"
        )));
    }

    if authority.starts_with('[') {
        let Some(close_idx) = authority.find(']') else {
            return Err(CiteError::BibParse(format!(
                "unclosed IPv6 host in remote CSL URL '{trimmed}'"
            )));
        };
        let host_inner = &authority[1..close_idx];
        let rest = &authority[close_idx + 1..];
        if host_inner.is_empty() || host_inner.contains('%') {
            return Err(CiteError::BibParse(format!(
                "invalid IPv6 host in remote CSL URL '{trimmed}'"
            )));
        }
        let v6: Ipv6Addr = host_inner.parse().map_err(|_| {
            CiteError::BibParse(format!(
                "invalid IPv6 address in remote CSL URL '{trimmed}'"
            ))
        })?;
        let (has_explicit_port, port) = if rest.is_empty() {
            (false, default_port)
        } else if let Some(p_str) = rest.strip_prefix(':') {
            (true, parse_valid_port(p_str, trimmed)?)
        } else {
            return Err(CiteError::BibParse(format!(
                "invalid host/port syntax in remote CSL URL '{trimmed}'"
            )));
        };
        let ip = IpAddr::V6(v6);
        if !is_ip_allowed(ip, allow_loopback_test) {
            return Err(CiteError::BibParse(format!(
                "refusing remote CSL URL '{trimmed}': non-public IPv6 address {ip} is disallowed"
            )));
        }
        let v6_str = v6.to_string();
        let normalized_url = if has_explicit_port {
            format!("{scheme_str}[{v6_str}]:{port}{tail}")
        } else {
            format!("{scheme_str}[{v6_str}]{tail}")
        };
        return Ok(ParsedRemoteUrl {
            normalized_url,
            is_https,
            host_for_dns: v6_str,
            port,
            literal_ip: Some(ip),
        });
    }

    if authority.contains('[') || authority.contains(']') {
        return Err(CiteError::BibParse(format!(
            "invalid host brackets in remote CSL URL '{trimmed}'"
        )));
    }
    let (host_raw, has_explicit_port, port) = if let Some((h, p_str)) = authority.split_once(':') {
        if p_str.contains(':') {
            return Err(CiteError::BibParse(format!(
                "invalid host/port syntax in remote CSL URL '{trimmed}'"
            )));
        }
        (h, true, parse_valid_port(p_str, trimmed)?)
    } else {
        (authority, false, default_port)
    };
    let host_norm = host_raw.strip_suffix('.').unwrap_or(host_raw);
    if host_norm.is_empty()
        || host_norm.starts_with('.')
        || host_norm.ends_with('.')
        || host_norm.contains("..")
    {
        return Err(CiteError::BibParse(format!(
            "invalid hostname in remote CSL URL '{trimmed}'"
        )));
    }
    if is_disallowed_hostname(host_norm) {
        return Err(CiteError::BibParse(format!(
            "refusing remote CSL URL '{trimmed}': local/internal hostname '{host_norm}' is disallowed"
        )));
    }
    let rebuild_url = |host: &str| -> String {
        if has_explicit_port {
            format!("{scheme_str}{host}:{port}{tail}")
        } else {
            format!("{scheme_str}{host}{tail}")
        }
    };
    if let Ok(v4) = host_norm.parse::<Ipv4Addr>() {
        let ip = IpAddr::V4(v4);
        if !is_ip_allowed(ip, allow_loopback_test) {
            return Err(CiteError::BibParse(format!(
                "refusing remote CSL URL '{trimmed}': non-public IPv4 address {ip} is disallowed"
            )));
        }
        let v4_str = v4.to_string();
        return Ok(ParsedRemoteUrl {
            normalized_url: rebuild_url(&v4_str),
            is_https,
            host_for_dns: v4_str,
            port,
            literal_ip: Some(ip),
        });
    }
    if is_obfuscated_numeric_ipv4(host_norm) {
        return Err(CiteError::BibParse(format!(
            "refusing remote CSL URL '{trimmed}': non-canonical numeric host '{host_norm}' is disallowed"
        )));
    }

    Ok(ParsedRemoteUrl {
        normalized_url: rebuild_url(host_norm),
        is_https,
        host_for_dns: host_norm.to_string(),
        port,
        literal_ip: None,
    })
}

fn resolve_public_pin_ip(
    parsed: &ParsedRemoteUrl,
    allow_loopback_test: bool,
) -> Result<Option<IpAddr>, CiteError> {
    if let Some(ip) = parsed.literal_ip {
        if !is_ip_allowed(ip, allow_loopback_test) {
            return Err(CiteError::BibParse(format!(
                "refusing remote CSL URL '{}': non-public IP {ip} is disallowed",
                parsed.normalized_url
            )));
        }
        return Ok(None);
    }
    let addrs: Vec<IpAddr> = (parsed.host_for_dns.as_str(), parsed.port)
        .to_socket_addrs()
        .map_err(|err| {
            CiteError::Connector(format!(
                "DNS resolution failed for '{}': {err}",
                parsed.host_for_dns
            ))
        })?
        .map(|sa| sa.ip())
        .collect();
    if addrs.is_empty() {
        return Err(CiteError::Connector(format!(
            "DNS resolution returned no addresses for '{}'",
            parsed.host_for_dns
        )));
    }
    for &ip in &addrs {
        if !is_ip_allowed(ip, allow_loopback_test) {
            return Err(CiteError::BibParse(format!(
                "refusing remote CSL URL '{}': host '{}' resolved to non-public IP {ip}",
                parsed.normalized_url, parsed.host_for_dns
            )));
        }
    }
    let chosen = addrs
        .iter()
        .copied()
        .find(|ip| ip.is_ipv4())
        .or_else(|| addrs.first().copied());
    Ok(chosen)
}

/// Validates a remote CSL URL against SSRF and scheme rules (`https://`, or `http://`
/// only when `allow_http` is `true`, rejecting loopback, link-local, RFC1918, ULA, CGNAT,
/// unspecified, multicast, IPv4-mapped IPv6, and localhost aliases).
pub fn validate_remote_csl_url(raw_url: &str, allow_http: bool) -> Result<String, CiteError> {
    validate_remote_url(raw_url, allow_http)
}

fn validate_remote_url(raw_url: &str, allow_http: bool) -> Result<String, CiteError> {
    let parsed = parse_and_validate_remote_url(raw_url, allow_http, is_loopback_allowed_in_test())?;
    Ok(parsed.normalized_url)
}

fn parse_curl_meta_and_body(stdout: &[u8]) -> Option<(&[u8], u16, String)> {
    const META_PREFIX: &[u8] = b"\n__WORDX_CURL_META__:";
    let pos = stdout
        .windows(META_PREFIX.len())
        .rposition(|w| w == META_PREFIX)?;
    let body = &stdout[..pos];
    let meta_str = std::str::from_utf8(&stdout[pos + META_PREFIX.len()..]).ok()?;
    if meta_str.contains('\n') || meta_str.contains('\r') {
        return None;
    }
    let (code_str, redir_str) = meta_str.split_once('\t')?;
    let code = code_str.trim().parse::<u16>().ok()?;
    Some((body, code, redir_str.trim().to_string()))
}

fn next_hop_allow_http(allow_http: bool, started_https: bool) -> bool {
    allow_http && !started_https
}

fn format_curl_resolve_arg(host: &str, port: u16, ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => format!("{host}:{port}:{v4}"),
        IpAddr::V6(v6) => format!("{host}:{port}:[{v6}]"),
    }
}

fn curl_fetch_bytes(url: &str, allow_http: bool, max_bytes: usize) -> Result<Vec<u8>, CiteError> {
    let allow_loopback_test = is_loopback_allowed_in_test();
    let max_filesize_arg = max_bytes.to_string();

    #[cfg(windows)]
    const CURL_BIN: &str = "curl.exe";
    #[cfg(not(windows))]
    const CURL_BIN: &str = "curl";

    let mut current_url = url.to_string();
    let mut started_https = false;

    for hop in 0..=MAX_REMOTE_REDIRS {
        let hop_allow_http = if hop == 0 {
            allow_http
        } else {
            next_hop_allow_http(allow_http, started_https)
        };
        let parsed =
            parse_and_validate_remote_url(&current_url, hop_allow_http, allow_loopback_test)?;
        if hop == 0 {
            started_https = parsed.is_https;
        }
        let pin_ip = resolve_public_pin_ip(&parsed, allow_loopback_test)?;
        let proto_arg = if parsed.is_https {
            "=https"
        } else {
            "=http,https"
        };
        let proto_redir_arg = if started_https || !allow_http {
            "=https"
        } else {
            "=http,https"
        };

        let mut cmd = Command::new(CURL_BIN);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        // Do not pass `--location` so `curl` cannot follow redirects to private/loopback IPs
        // without Rust-side SSRF validation and `--resolve` DNS pinning on every hop.
        cmd.args([
            "--silent",
            "--show-error",
            "--fail",
            "--proto",
            proto_arg,
            "--proto-redir",
            proto_redir_arg,
            "--max-redirs",
            "5",
            "--max-time",
            "20",
            "--max-filesize",
            &max_filesize_arg,
            "--write-out",
            "\n__WORDX_CURL_META__:%{http_code}\t%{redirect_url}",
        ]);
        if let Some(ip) = pin_ip {
            cmd.args([
                "--resolve",
                &format_curl_resolve_arg(&parsed.host_for_dns, parsed.port, ip),
            ]);
        }
        cmd.arg(&parsed.normalized_url);

        let output = cmd.output().map_err(|err| {
            CiteError::Connector(format!(
                "failed to invoke {CURL_BIN} for '{}': {err}",
                parsed.normalized_url
            ))
        })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let detail = if stderr.is_empty() {
                format!("exit status {}", output.status)
            } else {
                stderr
            };
            return Err(CiteError::Connector(format!(
                "remote CSL fetch failed for '{}': {detail}",
                parsed.normalized_url
            )));
        }
        let Some((body, http_code, redirect_url)) = parse_curl_meta_and_body(&output.stdout) else {
            return Err(CiteError::Connector(format!(
                "remote CSL fetch returned malformed response metadata for '{}'",
                parsed.normalized_url
            )));
        };
        if (300..400).contains(&http_code) {
            if hop >= MAX_REMOTE_REDIRS {
                return Err(CiteError::Connector(format!(
                    "remote CSL fetch exceeded maximum redirects ({MAX_REMOTE_REDIRS})"
                )));
            }
            if redirect_url.is_empty() {
                return Err(CiteError::Connector(format!(
                    "remote CSL fetch returned HTTP {http_code} without permitted Location for '{}'",
                    parsed.normalized_url
                )));
            }
            current_url = redirect_url;
            continue;
        }
        if !(200..300).contains(&http_code) {
            return Err(CiteError::Connector(format!(
                "remote CSL fetch returned unexpected HTTP {http_code} for '{}'",
                parsed.normalized_url
            )));
        }
        if body.len() > max_bytes {
            return Err(CiteError::BibParse(format!(
                "remote payload from '{}' exceeds {} byte limit",
                parsed.normalized_url, max_bytes
            )));
        }
        if body.is_empty() {
            return Err(CiteError::BibParse(format!(
                "remote payload from '{}' is empty",
                parsed.normalized_url
            )));
        }
        return Ok(body.to_vec());
    }

    Err(CiteError::Connector(format!(
        "remote CSL fetch exceeded maximum redirects ({MAX_REMOTE_REDIRS})"
    )))
}

fn find_configured_source<'a>(
    configured_sources: &'a BTreeMap<String, CslSourceOverride>,
    source_name: &str,
) -> Option<&'a CslSourceOverride> {
    configured_sources.get(source_name).or_else(|| {
        configured_sources
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(source_name))
            .map(|(_, v)| v)
    })
}

fn non_empty_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub(crate) fn resolve_source_endpoints(
    source_opt: Option<&str>,
    cli_repo_url: Option<&str>,
    cli_index_url: Option<&str>,
    env_repo_url: Option<&str>,
    env_index_url: Option<&str>,
    configured_sources: &BTreeMap<String, CslSourceOverride>,
) -> Result<(String, Option<String>, Option<String>), CiteError> {
    let source_name = non_empty_opt(source_opt).unwrap_or_else(|| "zotero".to_string());
    let source_low = source_name.to_ascii_lowercase();
    let cfg_entry = find_configured_source(configured_sources, &source_name);

    let (default_repo, default_index) = match source_low.as_str() {
        "zotero" => (
            Some(DEFAULT_ZOTERO_REPO_URL.to_string()),
            Some(DEFAULT_ZOTERO_INDEX_URL.to_string()),
        ),
        "csl-cn" => (
            Some(DEFAULT_CSL_CN_REPO_URL.to_string()),
            Some(DEFAULT_CSL_CN_INDEX_URL.to_string()),
        ),
        _ => (None, None),
    };

    let has_cli_or_env = non_empty_opt(cli_repo_url).is_some()
        || non_empty_opt(cli_index_url).is_some()
        || non_empty_opt(env_repo_url).is_some()
        || non_empty_opt(env_index_url).is_some();

    if default_repo.is_none() && cfg_entry.is_none() && !has_cli_or_env {
        return Err(CiteError::BibParse(format!(
            "unknown CSL source '{source_name}' (expected 'zotero', 'csl-cn', or [csl_sources.{source_name}] in config.toml)"
        )));
    }

    let resolved_repo = non_empty_opt(cli_repo_url)
        .or_else(|| non_empty_opt(env_repo_url))
        .or_else(|| cfg_entry.and_then(|c| non_empty_opt(c.repo_url.as_deref())))
        .or(default_repo);

    let resolved_index = non_empty_opt(cli_index_url)
        .or_else(|| non_empty_opt(env_index_url))
        .or_else(|| cfg_entry.and_then(|c| non_empty_opt(c.index_url.as_deref())))
        .or(default_index);

    Ok((source_name, resolved_repo, resolved_index))
}

fn percent_encode_url_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(*byte as char);
            }
            _ => encoded.push_str(&format!("%{:02X}", byte)),
        }
    }
    encoded
}

fn expand_repo_url_template(template: &str, slug: &str) -> String {
    let encoded_slug = percent_encode_url_segment(slug);
    let trimmed = template.trim();
    if trimmed.contains("{slug}") {
        trimmed.replace("{slug}", &encoded_slug)
    } else {
        format!("{}/{encoded_slug}.csl", trimmed.trim_end_matches('/'))
    }
}

fn canonical_slug_for_remote_fetch(slug: &str, source_name: &str) -> String {
    if source_name.eq_ignore_ascii_case("csl-cn") {
        return slug.to_string();
    }
    for entry in builtin_journal_catalog() {
        if eq_unicode_ci(&entry.slug, slug)
            || eq_unicode_ci(&entry.alias, slug)
            || entry.aliases.iter().any(|a| eq_unicode_ci(a, slug))
        {
            return entry.slug.clone();
        }
    }
    slug.to_string()
}

fn url_tail_slug_hint(raw_url: &str) -> Option<String> {
    let no_frag = raw_url.split('#').next().unwrap_or(raw_url);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);
    let tail = no_query.trim_end_matches('/').rsplit('/').next()?;
    validate_safe_csl_slug(tail).ok()
}

fn derive_safe_installed_slug(
    parsed_slug: &str,
    fallback_hint: Option<&str>,
) -> Result<String, CiteError> {
    let trimmed = parsed_slug.trim();
    if trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return validate_safe_csl_slug(parsed_slug);
    }
    match validate_safe_csl_slug(parsed_slug) {
        Ok(s) => Ok(s),
        Err(orig_err) => {
            if let Some(hint) = fallback_hint
                && let Ok(s) = validate_safe_csl_slug(hint)
            {
                return Ok(s);
            }
            Err(orig_err)
        }
    }
}

/// Predicts the target `<slug>` filename stem that `fetch_csl_style` will install for
/// `slug_or_url` (when determinable before download).
pub fn expected_csl_fetch_slug(
    slug_or_url: &str,
    source: Option<&str>,
) -> Result<Option<String>, CiteError> {
    let raw = slug_or_url.trim();
    if raw.is_empty() {
        return Err(CiteError::BibParse("empty style slug or URL".to_string()));
    }
    let low = raw.to_ascii_lowercase();
    if low.starts_with("http://") || low.starts_with("https://") {
        return Ok(url_tail_slug_hint(raw));
    }
    if raw.contains("://") {
        return Err(CiteError::BibParse(format!(
            "unsupported remote URL scheme in '{raw}' (expected https:// or http:// with --allow-http)"
        )));
    }
    let safe_slug = validate_safe_csl_slug(raw)?;
    let source_name = non_empty_opt(source).unwrap_or_else(|| "zotero".to_string());
    Ok(Some(canonical_slug_for_remote_fetch(
        &safe_slug,
        &source_name,
    )))
}

/// Fetches a `.csl` style from a direct URL, named source (`zotero`, `csl-cn`, or configured
/// `[csl_sources.<name>]`), or `--repo-url` template, validates its XML header (`<style>` + `<info>`
/// + `<id>` + `<title>`), and atomically installs it into `<styles_dir>/<slug>.csl`.
pub fn fetch_csl_style(
    slug_or_url: &str,
    styles_dir: Option<&Path>,
    opts: &CslFetchOptions,
) -> Result<StyleFetchReport, CiteError> {
    fetch_csl_style_with_overwrite(slug_or_url, styles_dir, opts, false)
}

/// Fetches and installs a `.csl` style like [`fetch_csl_style`], optionally enforcing
/// `no_overwrite` against `<styles_dir>/<slug>.csl` after resolving the installed slug.
pub fn fetch_csl_style_with_overwrite(
    slug_or_url: &str,
    styles_dir: Option<&Path>,
    opts: &CslFetchOptions,
    no_overwrite: bool,
) -> Result<StyleFetchReport, CiteError> {
    let raw = slug_or_url.trim();
    if raw.is_empty() {
        return Err(CiteError::BibParse("empty style slug or URL".to_string()));
    }
    let env_repo = std::env::var("WORDX_CSL_REPO_URL").ok();
    fetch_csl_style_with_env(raw, styles_dir, opts, env_repo.as_deref(), no_overwrite)
}

pub(crate) fn fetch_csl_style_with_env(
    raw: &str,
    styles_dir: Option<&Path>,
    opts: &CslFetchOptions,
    env_repo_url: Option<&str>,
    no_overwrite: bool,
) -> Result<StyleFetchReport, CiteError> {
    let low = raw.to_ascii_lowercase();
    let (source_label, fetch_url, fallback_slug_hint) = if low.starts_with("http://")
        || low.starts_with("https://")
    {
        let checked = validate_remote_url(raw, opts.allow_http)?;
        let hint = url_tail_slug_hint(&checked);
        ("direct-url".to_string(), checked, hint)
    } else if raw.contains("://") {
        return Err(CiteError::BibParse(format!(
            "unsupported remote URL scheme in '{raw}' (expected https:// or http:// with --allow-http)"
        )));
    } else {
        let safe_slug = validate_safe_csl_slug(raw)?;
        let (source_name, repo_opt, _) = resolve_source_endpoints(
            opts.source.as_deref(),
            opts.repo_url.as_deref(),
            None,
            env_repo_url,
            None,
            &opts.configured_sources,
        )?;
        let repo_url = repo_opt.ok_or_else(|| {
            CiteError::BibParse(format!(
                "CSL source '{source_name}' has no repo_url configured; pass --repo-url"
            ))
        })?;
        let effective_slug = canonical_slug_for_remote_fetch(&safe_slug, &source_name);
        let expanded = expand_repo_url_template(&repo_url, &effective_slug);
        let checked = validate_remote_url(&expanded, opts.allow_http)?;
        (source_name, checked, Some(effective_slug))
    };

    let dest_dir = discover_zotero_styles_dir(styles_dir, None).ok_or_else(|| {
        CiteError::BibParse(
            "unable to determine CSL styles directory; pass --styles-dir explicitly".to_string(),
        )
    })?;

    let bytes = curl_fetch_bytes(&fetch_url, opts.allow_http, MAX_REMOTE_CSL_BYTES)?;
    let mut style = parse_csl_style_header_from_reader(Cursor::new(&bytes), None)?;
    let install_slug = derive_safe_installed_slug(&style.slug, fallback_slug_hint.as_deref())?;
    style.slug = install_slug.clone();
    style.builtin_aliases = catalog_aliases_for(&install_slug, &style.id);

    let (dest_path, overwrote_existing) =
        write_csl_bytes_atomic(&bytes, &dest_dir, &install_slug, opts.dry_run, no_overwrite)?;
    let dest_redacted = redact_home_path(&dest_path.display().to_string());
    style.path = Some(dest_redacted.clone());
    style.installed = !opts.dry_run || overwrote_existing;

    Ok(StyleFetchReport {
        query: raw.to_string(),
        source: source_label,
        fetched_url: fetch_url,
        destination_path: dest_redacted,
        styles_dir: redact_home_path(&dest_dir.display().to_string()),
        dry_run: opts.dry_run,
        overwrote_existing,
        style,
    })
}

fn parse_remote_styles_json(
    bytes: &[u8],
    query_tokens: &[String],
    query_full_lower: &str,
    installed: &[CslStyleInfo],
    limit: usize,
) -> Result<(usize, Vec<RemoteCslStyleEntry>), CiteError> {
    let root: Value = serde_json::from_slice(bytes)?;
    let arr = match root {
        Value::Array(items) => items,
        Value::Object(ref map) => map
            .get("styles")
            .or_else(|| map.get("items"))
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| {
                CiteError::BibParse(
                    "invalid remote CSL styles index JSON: expected array or object with 'styles'"
                        .to_string(),
                )
            })?,
        _ => {
            return Err(CiteError::BibParse(
                "invalid remote CSL styles index JSON: expected top-level array".to_string(),
            ));
        }
    };

    let installed_by_slug: BTreeMap<String, &CslStyleInfo> = installed
        .iter()
        .map(|s| (s.slug.to_lowercase(), s))
        .collect();

    let is_non_dir_github_entry = |obj: &serde_json::Map<String, Value>| -> bool {
        obj.get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|t| {
                !t.eq_ignore_ascii_case("dir")
                    && !obj.contains_key("title")
                    && !obj.contains_key("href")
            })
    };

    let total_index_entries = arr
        .iter()
        .filter(|item| {
            item.as_object()
                .is_some_and(|obj| !is_non_dir_github_entry(obj))
        })
        .count();
    let effective_limit = if limit == 0 { 50 } else { limit };
    let mut matches = Vec::new();

    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if is_non_dir_github_entry(obj) {
            continue;
        }
        let is_github_dir = obj
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|t| t.eq_ignore_ascii_case("dir"));
        let explicit_title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let href = if is_github_dir {
            obj.get("href")
                .or_else(|| obj.get("id"))
                .or_else(|| obj.get("html_url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        } else {
            obj.get("href")
                .or_else(|| obj.get("id"))
                .or_else(|| obj.get("url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        };
        let raw_slug = obj
            .get("name")
            .or_else(|| obj.get("slug"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| href.as_deref().map(|h| slug_from_id_or_path(h, None)));
        let Some(slug) = raw_slug.filter(|s| !s.is_empty()) else {
            continue;
        };
        let title = if !explicit_title.is_empty() {
            explicit_title
        } else if is_github_dir {
            slug.clone()
        } else {
            String::new()
        };

        let categories: Vec<String> = obj
            .get("categories")
            .or_else(|| obj.get("fields"))
            .and_then(Value::as_array)
            .map(|vals| {
                vals.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let citation_format = obj
            .get("citation_format")
            .or_else(|| obj.get("citation-format"))
            .or_else(|| obj.get("format"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                categories
                    .iter()
                    .find(|c| {
                        matches!(
                            c.to_ascii_lowercase().as_str(),
                            "numeric" | "author-date" | "note" | "label" | "author"
                        )
                    })
                    .cloned()
            });

        let slug_low = slug.to_lowercase();
        let title_low = title.to_lowercase();
        let href_low = href.as_deref().unwrap_or("").to_lowercase();
        let cats_low: Vec<String> = categories.iter().map(|c| c.to_lowercase()).collect();

        let phrase_hit = slug_low.contains(query_full_lower)
            || title_low.contains(query_full_lower)
            || href_low.contains(query_full_lower)
            || cats_low.iter().any(|c| c.contains(query_full_lower));
        let token_hit = !query_tokens.is_empty()
            && query_tokens.iter().all(|tok| {
                slug_low.contains(tok)
                    || title_low.contains(tok)
                    || href_low.contains(tok)
                    || cats_low.iter().any(|c| c.contains(tok))
            });

        if phrase_hit || token_hit {
            let inst = installed_by_slug.get(&slug_low).copied();
            matches.push(RemoteCslStyleEntry {
                slug,
                title: if title.is_empty() {
                    href.clone().unwrap_or_default()
                } else {
                    title
                },
                href,
                citation_format,
                categories,
                installed: inst.is_some(),
                installed_path: inst.and_then(|s| s.path.clone()),
            });
            if matches.len() >= effective_limit {
                break;
            }
        }
    }

    Ok((total_index_entries, matches))
}

/// Queries a remote Zotero-compatible `styles.json` index via system `curl` and matches
/// styles against `query`. Never executes unless explicitly requested (`--remote`).
pub fn search_remote_csl_styles(
    query: &str,
    styles_dir: Option<&Path>,
    opts: &CslRemoteSearchOptions,
) -> Result<RemoteStyleSearchReport, CiteError> {
    let env_index = std::env::var("WORDX_CSL_INDEX_URL").ok();
    search_remote_csl_styles_with_env(query, styles_dir, opts, env_index.as_deref())
}

pub(crate) fn search_remote_csl_styles_with_env(
    query: &str,
    styles_dir: Option<&Path>,
    opts: &CslRemoteSearchOptions,
    env_index_url: Option<&str>,
) -> Result<RemoteStyleSearchReport, CiteError> {
    let q = query.trim();
    if q.is_empty() {
        return Err(CiteError::BibParse("empty style search query".to_string()));
    }
    let q_low = q.to_lowercase();
    let tokens: Vec<String> = q_low
        .split_whitespace()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .collect();

    let (source_name, _, index_opt) = resolve_source_endpoints(
        opts.source.as_deref(),
        None,
        opts.index_url.as_deref(),
        None,
        env_index_url,
        &opts.configured_sources,
    )?;
    let raw_index_url = index_opt.ok_or_else(|| {
        CiteError::BibParse(format!(
            "CSL source '{source_name}' has no default remote index_url; pass --index-url or configure [csl_sources.{source_name}].index_url"
        ))
    })?;
    let index_url = validate_remote_url(&raw_index_url, opts.allow_http)?;

    let resolved_dir = discover_zotero_styles_dir(styles_dir, None);
    let candidate_dirs = candidate_csl_styles_dirs(styles_dir, None);
    let installed = scan_installed_csl_styles_in_dirs(&candidate_dirs)?;

    let bytes = curl_fetch_bytes(&index_url, opts.allow_http, MAX_REMOTE_INDEX_BYTES)?;
    let (total_index_entries, matches) =
        parse_remote_styles_json(&bytes, &tokens, &q_low, &installed, opts.limit)?;

    Ok(RemoteStyleSearchReport {
        query: q.to_string(),
        source: source_name,
        index_url,
        styles_dir: resolved_dir.map(|d| redact_home_path(&d.display().to_string())),
        total_index_entries,
        total_matches: matches.len(),
        matches,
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

    fn temp_test_dir(tag: &str) -> crate::TempDirGuard {
        crate::TempDirGuard::create_unique(&format!("wordx_csl_{tag}"))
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
        let empty_styles = temp_test_dir("catalog_empty");
        let r_nat = resolve_journal_style("nature", Some(empty_styles.path())).unwrap();
        assert_eq!(r_nat.style_uri, "http://www.zotero.org/styles/nature");
        assert_eq!(r_nat.preview_style, PreviewCiteStyle::NatureNumeric);
        assert_eq!(r_nat.citation_format, "numeric");

        let r_gb = resolve_journal_style("gbt7714-numeric", Some(empty_styles.path())).unwrap();
        assert_eq!(
            r_gb.style_uri,
            "http://www.zotero.org/styles/chinese-gb7714-2015-numeric"
        );
        assert_eq!(r_gb.default_locale, "zh-CN");
        assert_eq!(r_gb.preview_style, PreviewCiteStyle::Gbt7714Numeric);

        let r_jclim = resolve_journal_style("jclim", Some(empty_styles.path())).unwrap();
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
        assert_eq!(builtins.styles.len(), 19);
        assert_eq!(
            builtins.styles.iter().filter(|s| s.slug == "apa").count(),
            1
        );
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

    fn spawn_mock_http_server(
        routes: Vec<(&'static str, &'static str, Vec<u8>)>,
        max_requests: usize,
    ) -> (u16, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for _ in 0..max_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut req_buf = [0u8; 4096];
                let mut total = 0usize;
                while total < req_buf.len() {
                    match stream.read(&mut req_buf[total..]) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            total += n;
                            if req_buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let req_str = String::from_utf8_lossy(&req_buf[..total]);
                let path = req_str
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                if let Some((_, status, body)) = routes.iter().find(|(p, _, _)| *p == path) {
                    let hdr = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let body = b"<html><body>404 Not Found</body></html>";
                    let hdr = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(body);
                }
                let _ = stream.flush();
            }
        });
        (port, handle)
    }

    #[test]
    fn apa_dedup_and_official_gbt7714_slug_matching_work() {
        let dir = temp_test_dir("apa_gbt");
        let styles_dir = dir.join("styles");
        fs::create_dir_all(&styles_dir).unwrap();

        let catalog = builtin_journal_catalog();
        let apa_entries: Vec<_> = catalog.iter().filter(|e| e.slug == "apa").collect();
        assert_eq!(apa_entries.len(), 1);
        assert!(apa_entries[0].aliases.contains(&"apa7".to_string()));
        assert!(
            apa_entries[0]
                .aliases
                .contains(&"apa-7th-edition".to_string())
        );

        let apa_by_apa7 = resolve_journal_style("apa7", Some(&styles_dir)).unwrap();
        assert_eq!(apa_by_apa7.slug, "apa");
        assert_eq!(apa_by_apa7.matched_alias.as_deref(), Some("apa"));

        let official_num_csl = concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="zh-CN">"#,
            r#"<info><title>China National Standard GB/T 7714-2015 (numeric, 中文)</title>"#,
            r#"<id>http://www.zotero.org/styles/china-national-standard-gb-t-7714-2015-numeric</id>"#,
            r#"<category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
        );
        fs::write(
            styles_dir.join("china-national-standard-gb-t-7714-2015-numeric.csl"),
            official_num_csl,
        )
        .unwrap();

        let official_ay_csl = concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="zh-CN">"#,
            r#"<info><title>China National Standard GB/T 7714-2015 (author-date, 中文)</title>"#,
            r#"<id>http://www.zotero.org/styles/china-national-standard-gb-t-7714-2015-author-date</id>"#,
            r#"<category citation-format="author-date"/></info><citation><layout/></citation></style>"#,
        );
        fs::write(
            styles_dir.join("china-national-standard-gb-t-7714-2015-author-date.csl"),
            official_ay_csl,
        )
        .unwrap();

        let builtins = list_csl_styles(Some(&styles_dir), None, true).unwrap();
        assert_eq!(
            builtins.styles.iter().filter(|s| s.slug == "apa").count(),
            1
        );
        assert!(
            builtins
                .styles
                .iter()
                .any(|s| s.slug == "china-national-standard-gb-t-7714-2015-numeric" && s.installed)
        );
        assert!(builtins.styles.iter().any(|s| s.slug
            == "china-national-standard-gb-t-7714-2015-author-date"
            && s.installed));

        let r_num = resolve_journal_style("gbt7714-numeric", Some(&styles_dir)).unwrap();
        assert!(r_num.installed);
        assert_eq!(r_num.slug, "china-national-standard-gb-t-7714-2015-numeric");
        assert_eq!(r_num.preview_style, PreviewCiteStyle::Gbt7714Numeric);

        let r_ay = resolve_journal_style("gbt7714-author-date", Some(&styles_dir)).unwrap();
        assert!(r_ay.installed);
        assert_eq!(
            r_ay.slug,
            "china-national-standard-gb-t-7714-2015-author-date"
        );
        assert_eq!(r_ay.preview_style, PreviewCiteStyle::Gbt7714AuthorYear);
    }

    #[test]
    fn zotero_free_fallback_dir_and_multi_dir_scan_work() {
        let dir = temp_test_dir("zotero_free_fallback");
        let fake_home = dir.join("home");
        let fake_appdata = dir.join("appdata");
        fs::create_dir_all(&fake_home).unwrap();
        fs::create_dir_all(&fake_appdata).unwrap();

        // Without ~/Zotero/styles, falls back to ~/.config/wordx/styles (Unix) or %APPDATA%\wordx\styles (Windows)
        let resolved_no_zotero = crate::zotero_db::discover_zotero_styles_dir_with_roots(
            None,
            None,
            None,
            None,
            &[],
            Some(&fake_home),
            Some(&fake_appdata),
        )
        .unwrap();
        #[cfg(windows)]
        assert_eq!(
            resolved_no_zotero,
            fake_appdata.join("wordx").join("styles")
        );
        #[cfg(not(windows))]
        assert_eq!(
            resolved_no_zotero,
            fake_home.join(".config").join("wordx").join("styles")
        );

        // Once ~/Zotero/styles exists, it takes precedence over fallback
        let zotero_styles = fake_home.join("Zotero").join("styles");
        fs::create_dir_all(&zotero_styles).unwrap();
        let resolved_with_zotero = crate::zotero_db::discover_zotero_styles_dir_with_roots(
            None,
            None,
            None,
            None,
            &[],
            Some(&fake_home),
            Some(&fake_appdata),
        )
        .unwrap();
        assert_eq!(resolved_with_zotero, zotero_styles);

        // Multi-dir merge scans both directories without requiring Zotero Desktop
        let fallback_styles = fake_home.join(".config").join("wordx").join("styles");
        fs::create_dir_all(&fallback_styles).unwrap();
        fs::write(
            zotero_styles.join("nature.csl"),
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0">"#,
                r#"<info><title>Nature</title><id>http://www.zotero.org/styles/nature</id><category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
            ),
        )
        .unwrap();
        fs::write(
            fallback_styles.join("ieee.csl"),
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0">"#,
                r#"<info><title>IEEE</title><id>http://www.zotero.org/styles/ieee</id><category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
            ),
        )
        .unwrap();
        let merged = scan_installed_csl_styles_in_dirs(&[zotero_styles, fallback_styles]).unwrap();
        let slugs: Vec<&str> = merged.iter().map(|s| s.slug.as_str()).collect();
        assert_eq!(slugs, vec!["ieee", "nature"]);
    }

    #[test]
    fn mock_http_fetch_search_remove_and_security_guards_work() {
        let dir = temp_test_dir("mock_http");
        let styles_dir = dir.join("styles");
        fs::create_dir_all(&styles_dir).unwrap();

        let custom_csl = concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">"#,
            r#"<info><title>Custom Hydrological Journal</title><id>https://example.org/styles/custom-hydro</id><category citation-format="author-date"/></info><citation><layout/></citation></style>"#,
        )
        .as_bytes()
        .to_vec();

        let tpl_csl = concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="zh-CN">"#,
            r#"<info><title>Template CN Numeric</title><id>https://example.org/styles/cn-num-test</id><category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
        )
        .as_bytes()
        .to_vec();

        let html_err = b"<!DOCTYPE html><html><body>Error 500</body></html>".to_vec();
        let index_json = serde_json::json!([
            {
                "title": "Custom Hydrological Journal",
                "name": "custom-hydro",
                "href": "https://example.org/styles/custom-hydro",
                "categories": ["author-date", "geology"]
            },
            {
                "title": "Ocean Science Letters",
                "name": "ocean-science-letters",
                "href": "https://example.org/styles/ocean-science-letters",
                "categories": ["numeric", "science"]
            }
        ])
        .to_string()
        .into_bytes();

        // 5 expected HTTP requests:
        // 1. direct URL fetch (dry_run)
        // 2. direct URL fetch (live)
        // 3. repo_url template fetch
        // 4. HTML rejection
        // 5. styles.json remote search
        let _loopback_guard = LoopbackTestGuard::enable();
        let (port, handle) = spawn_mock_http_server(
            vec![
                ("/direct/custom-hydro.csl", "200 OK", custom_csl),
                ("/styles/cn-num-test.csl", "200 OK", tpl_csl),
                ("/bad.csl", "200 OK", html_err),
                ("/styles.json", "200 OK", index_json),
            ],
            5,
        );

        let direct_url = format!("http://127.0.0.1:{port}/direct/custom-hydro.csl");

        // http:// refused when allow_http == false
        let denied = fetch_csl_style(
            &direct_url,
            Some(&styles_dir),
            &CslFetchOptions {
                allow_http: false,
                ..Default::default()
            },
        );
        assert!(denied.is_err());

        // Path traversal rejected immediately
        assert!(
            fetch_csl_style("../evil", Some(&styles_dir), &CslFetchOptions::default()).is_err()
        );
        assert!(remove_csl_style("../evil", Some(&styles_dir), false).is_err());
        assert!(remove_csl_style("a/b", Some(&styles_dir), false).is_err());

        // 1. Direct URL dry-run does not write
        let dry_fetch = fetch_csl_style(
            &direct_url,
            Some(&styles_dir),
            &CslFetchOptions {
                allow_http: true,
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(dry_fetch.dry_run);
        assert_eq!(dry_fetch.style.slug, "custom-hydro");
        assert!(!styles_dir.join("custom-hydro.csl").exists());

        // 2. Direct URL live install
        let live_fetch = fetch_csl_style(
            &direct_url,
            Some(&styles_dir),
            &CslFetchOptions {
                allow_http: true,
                dry_run: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!live_fetch.dry_run);
        assert!(styles_dir.join("custom-hydro.csl").is_file());

        // 3. --repo-url template fetch
        let tpl_fetch = fetch_csl_style(
            "cn-num-test",
            Some(&styles_dir),
            &CslFetchOptions {
                repo_url: Some(format!("http://127.0.0.1:{port}/styles/{{slug}}.csl")),
                allow_http: true,
                dry_run: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(tpl_fetch.style.slug, "cn-num-test");
        assert!(styles_dir.join("cn-num-test.csl").is_file());

        // 4. Rejects HTML error page
        let bad_url = format!("http://127.0.0.1:{port}/bad.csl");
        let bad_res = fetch_csl_style(
            &bad_url,
            Some(&styles_dir),
            &CslFetchOptions {
                allow_http: true,
                ..Default::default()
            },
        );
        assert!(bad_res.is_err());

        // 5. Remote search against mock styles.json marks locally installed custom-hydro as installed
        let remote_rep = search_remote_csl_styles(
            "custom",
            Some(&styles_dir),
            &CslRemoteSearchOptions {
                index_url: Some(format!("http://127.0.0.1:{port}/styles.json")),
                allow_http: true,
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(remote_rep.total_index_entries, 2);
        assert_eq!(remote_rep.total_matches, 1);
        assert_eq!(remote_rep.matches[0].slug, "custom-hydro");
        assert!(remote_rep.matches[0].installed);
        assert_eq!(
            remote_rep.matches[0].citation_format.as_deref(),
            Some("author-date")
        );

        // Safe remove: dry-run preserves file, live removes file
        let rm_dry = remove_csl_style("custom-hydro", Some(&styles_dir), true).unwrap();
        assert!(rm_dry.dry_run);
        assert!(styles_dir.join("custom-hydro.csl").is_file());

        let rm_live = remove_csl_style("custom-hydro", Some(&styles_dir), false).unwrap();
        assert!(!rm_live.dry_run);
        assert!(!styles_dir.join("custom-hydro.csl").exists());
        assert!(remove_csl_style("custom-hydro", Some(&styles_dir), false).is_err());

        handle.join().unwrap();
    }

    #[test]
    fn source_endpoint_precedence_cli_gt_env_gt_config_gt_default() {
        let mut cfg = BTreeMap::new();
        cfg.insert(
            "zotero".to_string(),
            CslSourceOverride {
                repo_url: Some("https://cfg.example.org/{slug}.csl".to_string()),
                index_url: Some("https://cfg.example.org/styles.json".to_string()),
            },
        );
        cfg.insert(
            "lab".to_string(),
            CslSourceOverride {
                repo_url: Some("https://lab.example.org/{slug}.csl".to_string()),
                index_url: None,
            },
        );

        // 1. Built-in default when no overrides
        let (src, repo, idx) =
            resolve_source_endpoints(None, None, None, None, None, &BTreeMap::new()).unwrap();
        assert_eq!(src, "zotero");
        assert_eq!(repo.as_deref(), Some(DEFAULT_ZOTERO_REPO_URL));
        assert_eq!(idx.as_deref(), Some(DEFAULT_ZOTERO_INDEX_URL));

        // 2. config.toml overrides built-in default
        let (_, repo, idx) =
            resolve_source_endpoints(Some("zotero"), None, None, None, None, &cfg).unwrap();
        assert_eq!(repo.as_deref(), Some("https://cfg.example.org/{slug}.csl"));
        assert_eq!(idx.as_deref(), Some("https://cfg.example.org/styles.json"));

        // 3. Env overrides config.toml
        let (_, repo, idx) = resolve_source_endpoints(
            Some("zotero"),
            None,
            None,
            Some("https://env.example.org/{slug}.csl"),
            Some("https://env.example.org/styles.json"),
            &cfg,
        )
        .unwrap();
        assert_eq!(repo.as_deref(), Some("https://env.example.org/{slug}.csl"));
        assert_eq!(idx.as_deref(), Some("https://env.example.org/styles.json"));

        // 4. CLI overrides env and config.toml
        let (_, repo, idx) = resolve_source_endpoints(
            Some("zotero"),
            Some("https://cli.example.org/{slug}.csl"),
            Some("https://cli.example.org/styles.json"),
            Some("https://env.example.org/{slug}.csl"),
            Some("https://env.example.org/styles.json"),
            &cfg,
        )
        .unwrap();
        assert_eq!(repo.as_deref(), Some("https://cli.example.org/{slug}.csl"));
        assert_eq!(idx.as_deref(), Some("https://cli.example.org/styles.json"));

        // 5. Named custom source from config.toml
        let (src, repo, _) =
            resolve_source_endpoints(Some("lab"), None, None, None, None, &cfg).unwrap();
        assert_eq!(src, "lab");
        assert_eq!(repo.as_deref(), Some("https://lab.example.org/{slug}.csl"));

        // 6. csl-cn default
        let (src, repo, idx) =
            resolve_source_endpoints(Some("csl-cn"), None, None, None, None, &cfg).unwrap();
        assert_eq!(src, "csl-cn");
        assert_eq!(repo.as_deref(), Some(DEFAULT_CSL_CN_REPO_URL));
        assert_eq!(idx.as_deref(), Some(DEFAULT_CSL_CN_INDEX_URL));
    }

    #[test]
    fn remote_large_zotero_index_csl_cn_github_index_and_slug_encoding() {
        assert_eq!(MAX_REMOTE_CSL_BYTES, 2 * 1024 * 1024);
        assert_eq!(MAX_REMOTE_INDEX_BYTES, 16 * 1024 * 1024);

        let dir = temp_test_dir("remote_index_slug");
        let styles_dir = dir.join("styles");
        fs::create_dir_all(&styles_dir).unwrap();

        // Verify percent-encoding of CJK/special slugs when building fetch URLs.
        assert_eq!(
            percent_encode_url_segment("nature-1_0.~test"),
            "nature-1_0.~test"
        );
        let cjk_slug = "清华大学 (2024)";
        let encoded_cjk = percent_encode_url_segment(cjk_slug);
        assert_eq!(
            encoded_cjk,
            "%E6%B8%85%E5%8D%8E%E5%A4%A7%E5%AD%A6%20%282024%29"
        );
        let expanded_csl_cn = expand_repo_url_template(DEFAULT_CSL_CN_REPO_URL, cjk_slug);
        assert_eq!(
            expanded_csl_cn,
            "https://raw.githubusercontent.com/zotero-chinese/styles/main/src/%E6%B8%85%E5%8D%8E%E5%A4%A7%E5%AD%A6%20%282024%29/%E6%B8%85%E5%8D%8E%E5%A4%A7%E5%AD%A6%20%282024%29.csl"
        );

        // Build > 2 MiB Zotero-style index JSON (simulating ~2.99 MiB styles.json).
        let filler_desc = "x".repeat(2048);
        let mut large_entries = Vec::with_capacity(1100);
        for i in 0..1080 {
            large_entries.push(serde_json::json!({
                "title": format!("Filler Style {i} {filler_desc}"),
                "name": format!("filler-style-{i}"),
                "href": format!("https://example.org/styles/filler-style-{i}"),
                "categories": ["generic-base"]
            }));
        }
        large_entries.push(serde_json::json!({
            "title": "Large Index Target Style",
            "name": "large-index-target",
            "href": "https://example.org/styles/large-index-target",
            "categories": ["numeric", "science"]
        }));
        let large_index_bytes = serde_json::to_vec(&large_entries).unwrap();
        assert!(
            large_index_bytes.len() > MAX_REMOTE_CSL_BYTES,
            "expected > 2 MiB index JSON, got {} bytes",
            large_index_bytes.len()
        );

        let oversized_csl = vec![b' '; MAX_REMOTE_CSL_BYTES + 1];

        let github_cn_index = serde_json::json!([
            {
                "name": "README.md",
                "path": "src/README.md",
                "type": "file",
                "url": "https://api.github.com/repos/zotero-chinese/styles/contents/src/README.md"
            },
            {
                "name": "gb-t-7714-2015-numerical",
                "path": "src/gb-t-7714-2015-numerical",
                "type": "dir"
            },
            {
                "name": cjk_slug,
                "path": format!("src/{cjk_slug}"),
                "type": "dir",
                "html_url": format!("https://github.com/zotero-chinese/styles/tree/main/src/{encoded_cjk}"),
                "url": format!("https://api.github.com/repos/zotero-chinese/styles/contents/src/{encoded_cjk}")
            }
        ])
        .to_string()
        .into_bytes();

        let cjk_csl = concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="zh-CN">"#,
            r#"<info><title>清华大学 (2024)</title><id>https://zotero-chinese.com/styles/清华大学 (2024)</id><category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
        )
        .as_bytes()
        .to_vec();

        let cjk_route = "/src/%E6%B8%85%E5%8D%8E%E5%A4%A7%E5%AD%A6%20%282024%29/%E6%B8%85%E5%8D%8E%E5%A4%A7%E5%AD%A6%20%282024%29.csl";

        // 5 expected HTTP requests:
        // 1. > 2 MiB Zotero index search
        // 2. > 2 MiB .csl rejection
        // 3. csl-cn GitHub Contents API search (CJK query)
        // 4. csl-cn GitHub Contents API search (ASCII query)
        // 5. csl-cn percent-encoded CJK slug fetch
        let _loopback_guard = LoopbackTestGuard::enable();
        let (port, handle) = spawn_mock_http_server(
            vec![
                ("/large-styles.json", "200 OK", large_index_bytes),
                ("/oversized.csl", "200 OK", oversized_csl),
                ("/gh-cn-src", "200 OK", github_cn_index),
                (cjk_route, "200 OK", cjk_csl),
            ],
            5,
        );

        // 1. Large (> 2 MiB) Zotero index JSON succeeds
        let large_rep = search_remote_csl_styles(
            "large-index-target",
            Some(&styles_dir),
            &CslRemoteSearchOptions {
                source: Some("zotero".to_string()),
                index_url: Some(format!("http://127.0.0.1:{port}/large-styles.json")),
                allow_http: true,
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(large_rep.total_index_entries, 1081);
        assert_eq!(large_rep.total_matches, 1);
        assert_eq!(large_rep.matches[0].slug, "large-index-target");

        // 2. .csl file download still enforces MAX_REMOTE_CSL_BYTES (2 MiB)
        let oversized_err = fetch_csl_style(
            &format!("http://127.0.0.1:{port}/oversized.csl"),
            Some(&styles_dir),
            &CslFetchOptions {
                allow_http: true,
                ..Default::default()
            },
        );
        assert!(oversized_err.is_err());

        // 3. csl-cn GitHub Contents API parsing (CJK dir entry, skips type=="file")
        let cn_cjk_rep = search_remote_csl_styles(
            "清华",
            Some(&styles_dir),
            &CslRemoteSearchOptions {
                source: Some("csl-cn".to_string()),
                index_url: Some(format!("http://127.0.0.1:{port}/gh-cn-src")),
                allow_http: true,
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cn_cjk_rep.source, "csl-cn");
        assert_eq!(cn_cjk_rep.total_index_entries, 2);
        assert_eq!(cn_cjk_rep.total_matches, 1);
        assert_eq!(cn_cjk_rep.matches[0].slug, cjk_slug);
        assert_eq!(cn_cjk_rep.matches[0].title, cjk_slug);

        // 4. csl-cn GitHub Contents API parsing (ASCII dir entry without html_url)
        let cn_ascii_rep = search_remote_csl_styles(
            "gb-t-7714",
            Some(&styles_dir),
            &CslRemoteSearchOptions {
                source: Some("csl-cn".to_string()),
                index_url: Some(format!("http://127.0.0.1:{port}/gh-cn-src")),
                allow_http: true,
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cn_ascii_rep.total_matches, 1);
        assert_eq!(cn_ascii_rep.matches[0].slug, "gb-t-7714-2015-numerical");
        assert_eq!(cn_ascii_rep.matches[0].title, "gb-t-7714-2015-numerical");
        assert!(cn_ascii_rep.matches[0].href.is_none());

        // 5. Fetch CJK/special slug encodes URL path segment and installs cleanly
        let cjk_fetch = fetch_csl_style(
            cjk_slug,
            Some(&styles_dir),
            &CslFetchOptions {
                source: Some("csl-cn".to_string()),
                repo_url: Some(format!("http://127.0.0.1:{port}/src/{{slug}}/{{slug}}.csl")),
                allow_http: true,
                dry_run: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            cjk_fetch.fetched_url,
            format!("http://127.0.0.1:{port}/src/{encoded_cjk}/{encoded_cjk}.csl")
        );
        assert_eq!(cjk_fetch.style.slug, cjk_slug);
        assert!(styles_dir.join(format!("{cjk_slug}.csl")).is_file());

        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn remove_csl_style_rejects_symlink_escape() {
        let dir = temp_test_dir("rm_symlink_escape");
        let styles_dir = dir.join("styles");
        let outside_dir = dir.join("outside");
        fs::create_dir_all(&styles_dir).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        let outside_file = outside_dir.join("outside.csl");
        fs::write(&outside_file, "do-not-delete").unwrap();
        let symlink_path = styles_dir.join("escape.csl");
        std::os::unix::fs::symlink(&outside_file, &symlink_path).unwrap();

        let err = remove_csl_style("escape", Some(&styles_dir), false).unwrap_err();
        assert!(
            err.to_string().contains("outside styles directory"),
            "unexpected error: {err}"
        );
        assert!(outside_file.is_file());
    }

    struct LoopbackTestGuard {
        prev: bool,
    }

    impl LoopbackTestGuard {
        fn enable() -> Self {
            let prev = ALLOW_LOOPBACK_IN_TESTS.with(|c| {
                let old = c.get();
                c.set(true);
                old
            });
            Self { prev }
        }
    }

    impl Drop for LoopbackTestGuard {
        fn drop(&mut self) {
            ALLOW_LOOPBACK_IN_TESTS.with(|c| c.set(self.prev));
        }
    }

    #[test]
    fn remote_csl_ssrf_url_validation_rejects_non_public_targets() {
        let dir = temp_test_dir("ssrf_validate");
        let blocked = [
            // Loopback
            "http://127.0.0.1/styles.json",
            "https://127.0.0.1:8443/styles.json",
            "https://127.255.255.254/styles.json",
            "http://[::1]:8080/styles.json",
            "https://[::1]/styles.json",
            // Link-local & cloud metadata
            "http://169.254.169.254/latest/meta-data/",
            "https://169.254.169.254/latest/meta-data/",
            "https://[fe80::1]/styles.json",
            "https://[fe80::1%eth0]/styles.json",
            "https://metadata.google.internal/computeMetadata/v1/",
            // Private RFC1918 & IPv6 ULA
            "https://10.0.0.1/styles.json",
            "https://172.16.0.1/styles.json",
            "https://172.31.255.254/styles.json",
            "https://192.168.1.1/styles.json",
            "https://[fc00::1]/styles.json",
            "https://[fd12:3456:789a::1]/styles.json",
            // CGNAT, unspecified, multicast, documentation
            "https://100.64.0.1/styles.json",
            "https://100.127.255.254/styles.json",
            "https://0.0.0.0/styles.json",
            "https://[::]/styles.json",
            "https://224.0.0.1/styles.json",
            "https://[ff02::1]/styles.json",
            "https://[2001:db8::1]/styles.json",
            // IPv4-mapped & IPv4-compatible IPv6
            "https://[::ffff:127.0.0.1]/styles.json",
            "https://[::ffff:169.254.169.254]/styles.json",
            "https://[::ffff:7f00:1]/styles.json",
            "https://[::ffff:8.8.8.8]/styles.json",
            "https://[::127.0.0.1]/styles.json",
            // Localhost aliases & obfuscated IPv4
            "http://localhost/styles.json",
            "https://localhost./styles.json",
            "https://sub.localhost/styles.json",
            "https://localhost.localdomain/styles.json",
            "https://ip6-localhost/styles.json",
            "https://host.internal/styles.json",
            "https://2130706433/styles.json",
            "https://0x7f000001/styles.json",
            "https://0177.0.0.1/styles.json",
            "https://127.1/styles.json",
            // Authority smuggling, ports, schemes
            "https://www.zotero.org@127.0.0.1/styles.json",
            "https://www.zotero.org\\@127.0.0.1/styles.json",
            "https://www.zotero.org:0/styles.json",
            "https://www.zotero.org:99999/styles.json",
            "file:///etc/passwd",
            "gopher://127.0.0.1:6379/_INFO",
            "dict://127.0.0.1:11211/stats",
        ];

        for bad in blocked {
            assert!(
                validate_remote_csl_url(bad, true).is_err(),
                "expected SSRF rejection for '{bad}'"
            );
            assert!(
                fetch_csl_style(
                    bad,
                    Some(dir.path()),
                    &CslFetchOptions {
                        allow_http: true,
                        ..Default::default()
                    },
                )
                .is_err(),
                "expected fetch_csl_style rejection for '{bad}'"
            );
        }

        // Public HTTPS URL passes syntactic SSRF validation, while HTTP requires allow_http.
        assert!(validate_remote_csl_url("https://www.zotero.org/styles/nature", false).is_ok());
        assert!(validate_remote_csl_url("http://www.zotero.org/styles/nature", false).is_err());
        assert!(validate_remote_csl_url("http://www.zotero.org/styles/nature", true).is_ok());
        assert!(validate_remote_csl_url("https://93.184.216.34/styles.json", false).is_ok());
        assert!(
            validate_remote_csl_url(
                "https://[2606:2800:220:1:248:1893:25c8:1946]/styles.json",
                false
            )
            .is_ok()
        );
        assert!(!next_hop_allow_http(true, true));
        assert!(next_hop_allow_http(true, false));
        assert!(!next_hop_allow_http(false, false));
    }

    #[test]
    fn curl_fetch_blocks_ssrf_redirects_and_excessive_hops_and_enforces_no_overwrite() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let dir = temp_test_dir("redirect_ssrf");
        let styles_dir = dir.join("styles");
        fs::create_dir_all(&styles_dir).unwrap();

        let valid_csl = concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">"#,
            r#"<info><title>Redirected Style</title><id>https://example.org/styles/redir-target</id><category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
        )
        .as_bytes()
        .to_vec();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            // Serve 13 requests covering SSRF redirects, non-HTTP redirects, >5 hop loop,
            // valid 1-hop redirect, and dynamic-URL no_overwrite test.
            for _ in 0..13 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut req_buf = [0u8; 4096];
                let mut total = 0usize;
                while total < req_buf.len() {
                    match stream.read(&mut req_buf[total..]) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            total += n;
                            if req_buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let req_str = String::from_utf8_lossy(&req_buf[..total]);
                let path = req_str
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, location, body): (&str, Option<String>, &[u8]) = match path {
                    "/redir-metadata" => (
                        "302 Found",
                        Some("http://169.254.169.254/latest/meta-data/".to_string()),
                        b"",
                    ),
                    "/redir-private" => (
                        "302 Found",
                        Some("https://10.0.0.1/secret.csl".to_string()),
                        b"",
                    ),
                    "/redir-file" => ("302 Found", Some("file:///etc/passwd".to_string()), b""),
                    "/redir-gopher" => (
                        "302 Found",
                        Some("gopher://example.org:70/1".to_string()),
                        b"",
                    ),
                    "/redir-loop" => (
                        "302 Found",
                        Some(format!("http://127.0.0.1:{port}/redir-loop")),
                        b"",
                    ),
                    "/redir-ok" => (
                        "302 Found",
                        Some(format!("http://127.0.0.1:{port}/download?id=42")),
                        b"",
                    ),
                    "/download?id=42" => ("200 OK", None, &valid_csl),
                    _ => ("404 Not Found", None, b"not found"),
                };
                let mut hdr = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n", body.len());
                if let Some(loc) = location {
                    hdr.push_str(&format!("Location: {loc}\r\n"));
                }
                hdr.push_str("Connection: close\r\n\r\n");
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });

        let _loopback_guard = LoopbackTestGuard::enable();

        // 1. Redirect to link-local metadata 169.254.169.254 is blocked
        let err_meta = curl_fetch_bytes(
            &format!("http://127.0.0.1:{port}/redir-metadata"),
            true,
            MAX_REMOTE_CSL_BYTES,
        )
        .unwrap_err();
        assert!(err_meta.to_string().contains("non-public"), "{err_meta}");

        // 2. Redirect to RFC1918 private IP is blocked
        let err_priv = curl_fetch_bytes(
            &format!("http://127.0.0.1:{port}/redir-private"),
            true,
            MAX_REMOTE_CSL_BYTES,
        )
        .unwrap_err();
        assert!(err_priv.to_string().contains("non-public"), "{err_priv}");

        // 3. Redirect to file:// and gopher:// are blocked
        assert!(
            curl_fetch_bytes(
                &format!("http://127.0.0.1:{port}/redir-file"),
                true,
                MAX_REMOTE_CSL_BYTES,
            )
            .is_err()
        );
        assert!(
            curl_fetch_bytes(
                &format!("http://127.0.0.1:{port}/redir-gopher"),
                true,
                MAX_REMOTE_CSL_BYTES,
            )
            .is_err()
        );

        // 4. Exceeding 5 redirect hops is blocked (consumes 6 requests: hop 0..=5)
        let err_loop = curl_fetch_bytes(
            &format!("http://127.0.0.1:{port}/redir-loop"),
            true,
            MAX_REMOTE_CSL_BYTES,
        )
        .unwrap_err();
        assert!(
            err_loop.to_string().contains("maximum redirects"),
            "{err_loop}"
        );

        // 5. Valid 1-hop redirect installs style (consumes 2 requests)
        let fetched = fetch_csl_style_with_overwrite(
            &format!("http://127.0.0.1:{port}/redir-ok"),
            Some(&styles_dir),
            &CslFetchOptions {
                allow_http: true,
                dry_run: false,
                ..Default::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(fetched.style.slug, "redir-target");
        assert!(styles_dir.join("redir-target.csl").is_file());

        // 6. Re-fetching via opaque URL whose XML <id> resolves to existing slug refuses overwrite
        let sentinel = b"SENTINEL-KEEP-CSL";
        fs::write(styles_dir.join("redir-target.csl"), sentinel).unwrap();
        let ow_err = fetch_csl_style_with_overwrite(
            &format!("http://127.0.0.1:{port}/download?id=42"),
            Some(&styles_dir),
            &CslFetchOptions {
                allow_http: true,
                dry_run: false,
                ..Default::default()
            },
            true,
        )
        .unwrap_err();
        assert!(ow_err.to_string().contains("already exists"), "{ow_err}");
        assert_eq!(
            fs::read(styles_dir.join("redir-target.csl")).unwrap(),
            sentinel
        );

        handle.join().unwrap();
    }

    #[test]
    fn trailing_dot_strips_host_and_normalized_url_for_ssrf_pinning() {
        let parsed =
            parse_and_validate_remote_url("https://example.com./style.csl", false, false).unwrap();
        assert_eq!(parsed.host_for_dns, "example.com");
        assert_eq!(parsed.normalized_url, "https://example.com/style.csl");

        let parsed_port = parse_and_validate_remote_url(
            "https://example.com.:8443/style.csl?a=1#b",
            false,
            false,
        )
        .unwrap();
        assert_eq!(parsed_port.host_for_dns, "example.com");
        assert_eq!(
            parsed_port.normalized_url,
            "https://example.com:8443/style.csl?a=1#b"
        );
        assert_eq!(parsed_port.port, 8443);

        assert!(
            parse_and_validate_remote_url("https://localhost./style.csl", false, false).is_err()
        );
        assert!(
            parse_and_validate_remote_url("https://127.0.0.1./style.csl", false, false).is_err()
        );

        let v4: IpAddr = "93.184.216.34".parse().unwrap();
        let v6: IpAddr = "2606:2800:220:1:248:1893:25c8:1946".parse().unwrap();
        assert_eq!(
            format_curl_resolve_arg("example.com", 443, v4),
            "example.com:443:93.184.216.34"
        );
        assert_eq!(
            format_curl_resolve_arg("example.com", 443, v6),
            "example.com:443:[2606:2800:220:1:248:1893:25c8:1946]"
        );
    }

    #[test]
    fn expands_tilde_in_csl_style_paths() {
        let dir = temp_test_dir("tilde_expand");
        let fake_home = dir.path();
        let styles_sub = fake_home.join("my_styles");
        fs::create_dir_all(&styles_sub).unwrap();
        let csl_file = styles_sub.join("custom-tilde.csl");
        fs::write(
            &csl_file,
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">"#,
                r#"<info><title>Tilde Expanded Style</title><id>https://example.org/styles/custom-tilde</id><category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
            ),
        )
        .unwrap();

        let resolved = resolve_journal_style_with_home(
            "~/my_styles/custom-tilde.csl",
            None,
            Some(fake_home),
            true,
        )
        .unwrap();
        assert_eq!(resolved.slug, "custom-tilde");
        assert_eq!(resolved.title, "Tilde Expanded Style");

        let info = get_csl_style_info_with_home(
            "~/my_styles/custom-tilde.csl",
            None,
            Some(fake_home),
            true,
        )
        .unwrap();
        assert_eq!(info.title, "Tilde Expanded Style");

        let dest_dir = fake_home.join("dest_styles");
        let installed = install_csl_style_with_home(
            Path::new("~/my_styles/custom-tilde.csl"),
            Some(&dest_dir),
            false,
            Some(fake_home),
        )
        .unwrap();
        assert_eq!(installed.style.slug, "custom-tilde");
        assert!(dest_dir.join("custom-tilde.csl").is_file());
    }

    #[test]
    fn slug_or_uri_lookups_skip_direct_file_probing() {
        let dir = temp_test_dir("slug_or_uri_no_direct_file");
        let styles_dir = dir.path().join("styles");
        fs::create_dir_all(&styles_dir).unwrap();
        let outside_xml = dir.path().join("probe_target.xml");
        fs::write(&outside_xml, "<canary_root></canary_root>").unwrap();
        let outside_str = outside_xml.display().to_string();

        let info_err = get_csl_style_info_slug_or_uri(&outside_str, Some(&styles_dir))
            .unwrap_err()
            .to_string();
        assert!(
            !info_err.contains("canary_root"),
            "slug-only info must not read direct file: {info_err}"
        );
        assert!(
            info_err.contains("not found"),
            "expected not-found error, got: {info_err}"
        );

        let resolve_err = resolve_journal_style_slug_or_uri(&outside_str, Some(&styles_dir))
            .unwrap_err()
            .to_string();
        assert!(
            !resolve_err.contains("canary_root"),
            "slug-only resolve must not read direct file: {resolve_err}"
        );
        assert!(
            resolve_err.contains("unknown CSL style"),
            "expected unknown style error, got: {resolve_err}"
        );

        // Built-in aliases, URIs, and installed styles inside styles_dir still resolve.
        let nature = resolve_journal_style_slug_or_uri("nature", Some(&styles_dir)).unwrap();
        assert_eq!(nature.slug, "nature");
        let uri_style = resolve_journal_style_slug_or_uri(
            "http://www.zotero.org/styles/nature",
            Some(&styles_dir),
        )
        .unwrap();
        assert_eq!(uri_style.slug, "nature");

        let custom_csl = styles_dir.join("sandbox-custom.csl");
        fs::write(
            &custom_csl,
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">"#,
                r#"<info><title>Sandbox Custom Style</title><id>http://www.zotero.org/styles/sandbox-custom</id><category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
            ),
        )
        .unwrap();
        let installed_info =
            get_csl_style_info_slug_or_uri("sandbox-custom", Some(&styles_dir)).unwrap();
        assert_eq!(installed_info.title, "Sandbox Custom Style");
        let from_file = resolve_journal_style_from_file(&custom_csl).unwrap();
        assert_eq!(from_file.slug, "sandbox-custom");
        assert!(from_file.installed);
    }
}
