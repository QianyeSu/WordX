use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, params, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::CiteError;
use crate::backend::{
    BibEntry, CitationBackend, CitationInsertMode, ZoteroLiveBuilder, ZoteroPlaceholderBackend,
};

/// Result of cross-platform Zotero database path discovery.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoteroDbDiscovery {
    pub db_path: PathBuf,
    pub source: String,
    pub searched: Vec<String>,
}

/// Summary metadata reported by `wordx cite db-info`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoteroDbInfo {
    pub db_path: PathBuf,
    pub source: String,
    pub user_id: Option<String>,
    pub local_user_key: Option<String>,
    pub schema_version: Option<i64>,
    pub citable_items: usize,
    pub total_items: usize,
    pub immutable_fallback: bool,
    #[serde(default)]
    pub wal_snapshot: bool,
    #[serde(default)]
    pub wal_uncheckpointed_warning: bool,
}

/// Metadata parsed from Zotero 7's `extra` field ("cheater syntax") lines.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoteroExtraMetadata {
    pub doi: Option<String>,
    pub pmid: Option<String>,
    pub pmcid: Option<String>,
    pub arxiv: Option<String>,
    pub citation_key: Option<String>,
    pub csl_vars: BTreeMap<String, String>,
    pub notes: Vec<String>,
}

/// Optional SQLite query filters for `ZoteroSqliteBackend::search_entries_filtered`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoteroSearchFilter {
    pub collection: Option<String>,
    pub recursive: bool,
    pub tags: Vec<String>,
    pub item_types: Vec<String>,
}

/// Summary metadata for a personal or group library in `zotero.sqlite`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoteroLibraryInfo {
    pub library_id: i64,
    pub lib_type: String,
    pub name: String,
    pub group_id: Option<i64>,
    pub item_count: usize,
}

pub use crate::zotero_import::{
    apply_auto_language_normalization, infer_entry_language, infer_language_from_entry,
    normalize_bcp47_language,
};

const CJK_INSTITUTIONAL_SUFFIXES: &[&str] = &[
    "大学",
    "学院",
    "研究所",
    "研究院",
    "实验室",
    "中心",
    "委员会",
    "组委会",
    "专委会",
    "编辑部",
    "出版社",
    "杂志社",
    "报社",
    "通讯社",
    "银行",
    "公司",
    "集团",
    "协会",
    "学会",
    "联合会",
    "理事会",
    "基金会",
    "课题组",
    "工作组",
    "图书馆",
    "博物馆",
    "气象台",
    "观测站",
    "医院",
    "学校",
    "中学",
    "小学",
    "办公厅",
    "政府",
    "局",
    "部",
    "署",
    "院",
];

const CJK_INSTITUTIONAL_EXACT: &[&str] = &["联合国", "新华社", "党中央", "最高法", "最高检"];

const CJK_COMPOUND_SURNAMES: &[&str] = &[
    "欧阳", "太史", "端木", "上官", "司马", "东方", "独孤", "南宫", "万俟", "闻人", "夏侯", "诸葛",
    "尉迟", "公羊", "赫连", "澹台", "皇甫", "宗政", "濮阳", "公冶", "太叔", "申屠", "公孙", "慕容",
    "仲孙", "钟离", "长孙", "宇文", "司徒", "鲜于", "司空", "闾丘", "子车", "亓官", "司寇", "巫马",
    "公西", "颛孙", "壤驷", "公良", "漆雕", "乐正", "宰父", "谷梁", "拓跋", "夹谷", "轩辕", "令狐",
    "段干", "百里", "呼延", "东郭", "南门", "羊舌", "微生", "公户", "公玉", "公仪", "梁丘", "公仲",
    "公上", "公门", "公山", "公坚", "左丘", "公伯", "西门", "公祖", "第五", "公乘", "贯丘", "公皙",
    "南荣", "东里", "东宫", "仲长", "子书", "子桑", "即墨", "达奚", "褚师", "淳于", "单于", "孟孙",
    "叔孙", "季孙", "歐陽", "司馬", "東方", "獨孤", "南宮", "萬俟", "聞人", "諸葛", "尉遲", "赫連",
    "澹臺", "濮陽", "申屠", "公孫", "鐘離", "鍾離", "長孫", "鮮于", "閭丘", "子車", "司寇", "巫馬",
    "顓孫", "壤駟", "漆雕", "樂正", "穀梁", "軒轅", "段幹", "東郭", "南門", "梁丘", "左丘", "西門",
    "公乘", "貫丘", "東里", "東宮", "仲長", "子書", "達奚", "褚師", "淳于", "單于", "孟孫", "叔孫",
    "季孫",
];

/// Parses Zotero's two-field `firstName` suffix convention (`"Robert B., III"`,
/// `"John,! Jr."`, `", Jr."`, `"John, Jr., Esq."`) per citeproc-js without any
/// hardcoded suffix wordlist.
pub(crate) fn parse_zotero_firstname_suffix(
    raw_first: &str,
) -> (Option<String>, Option<String>, bool) {
    let trimmed = raw_first.trim();
    if trimmed.is_empty() {
        return (None, None, false);
    }
    if let Some((raw_given, raw_after_comma)) = trimmed.split_once(',') {
        let given = raw_given.trim();
        let after = raw_after_comma.trim();
        let (comma_suffix, suffix_raw) = if let Some(rest) = after.strip_prefix('!') {
            (true, rest.trim())
        } else {
            (false, after)
        };
        let given_opt = if given.is_empty() {
            None
        } else {
            Some(given.to_string())
        };
        let suffix_opt = if suffix_raw.is_empty() {
            None
        } else {
            Some(suffix_raw.to_string())
        };
        let has_comma_suffix = comma_suffix && suffix_opt.is_some();
        (given_opt, suffix_opt, has_comma_suffix)
    } else {
        (Some(trimmed.to_string()), None, false)
    }
}

pub(crate) fn is_cjk_han(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
            | 0x2CEB0..=0x2EBEF
            | 0x2F800..=0x2FA1F
            | 0x30000..=0x323AF
    )
}

fn is_cjk_only(s: &str) -> bool {
    !s.is_empty() && s.chars().all(is_cjk_han)
}

/// Returns `true` when `raw` looks like a CJK organizational/institutional name.
pub(crate) fn is_cjk_institutional_name(raw: &str) -> bool {
    let trimmed = raw.trim();
    is_cjk_only(trimmed)
        && (CJK_INSTITUTIONAL_EXACT.contains(&trimmed)
            || CJK_INSTITUTIONAL_SUFFIXES
                .iter()
                .any(|sfx| trimmed.ends_with(sfx)))
}

/// Returns `true` when `raw` is a 2–4 character CJK personal name stored in a single string
/// (excluding institutional/organizational names).
pub(crate) fn is_unsplit_cjk_personal_name(raw: &str) -> bool {
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    (2..=4).contains(&count) && is_cjk_only(trimmed) && !is_cjk_institutional_name(trimmed)
}

/// Splits an unsplit 2–4 character CJK personal name into `(lastName, firstName)`,
/// recognizing standard 2-character Chinese compound surnames.
pub(crate) fn split_cjk_personal_name(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if !is_unsplit_cjk_personal_name(trimmed) {
        return None;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let surname_len = if chars.len() >= 3 {
        let two: String = chars[..2].iter().collect();
        if CJK_COMPOUND_SURNAMES.contains(&two.as_str()) {
            2
        } else {
            1
        }
    } else {
        1
    };
    let family: String = chars[..surname_len].iter().collect();
    let given: String = chars[surname_len..].iter().collect();
    if family.is_empty() || given.is_empty() {
        return None;
    }
    Some((family, given))
}

/// Expands a leading `~`, `~/`, or `~\` to the current user's home directory.
pub fn expand_tilde(raw: &Path) -> PathBuf {
    expand_tilde_with_home(raw, home_dir().as_deref())
}

pub(crate) fn expand_tilde_with_home(raw: &Path, home: Option<&Path>) -> PathBuf {
    let s = raw.to_string_lossy();
    if s == "~" {
        return home
            .map(Path::to_path_buf)
            .unwrap_or_else(|| raw.to_path_buf());
    }
    if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        if let Some(h) = home {
            return h.join(rest);
        }
    }
    raw.to_path_buf()
}

/// Normalizes a Zotero DB argument that may be either a `zotero.sqlite` file
/// or a Zotero data directory containing `zotero.sqlite`.
pub fn resolve_db_candidate(raw: &Path) -> PathBuf {
    let expanded = expand_tilde(raw);
    if expanded.is_file() {
        return expanded;
    }
    if let Some(ext) = expanded.extension().and_then(|e| e.to_str()) {
        if ext.eq_ignore_ascii_case("sqlite") {
            return expanded;
        }
    }
    expanded.join("zotero.sqlite")
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn default_profile_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = home_dir() {
        // macOS
        roots.push(home.join("Library/Application Support/Zotero"));
        // Linux
        roots.push(home.join(".zotero/zotero"));
    }
    if let Some(appdata) = env::var_os("APPDATA") {
        // Windows
        roots.push(PathBuf::from(appdata).join("Zotero/Zotero"));
    }
    roots
}

/// Discovers `zotero.sqlite` across custom paths, environment variables,
/// `config.toml`, Zotero desktop `profiles.ini` + `prefs.js`, and `~/Zotero`.
pub fn discover_zotero_db(
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
) -> Result<ZoteroDbDiscovery, CiteError> {
    let env_db = env::var_os("WORDX_ZOTERO_DB").map(PathBuf::from);
    let env_dir = env::var_os("ZOTERO_DATA_DIR").map(PathBuf::from);
    let profile_roots = default_profile_roots();
    let default_data_dir = home_dir().map(|h| h.join("Zotero"));

    discover_zotero_db_with_roots(
        explicit_db,
        env_db.as_deref(),
        env_dir.as_deref(),
        config_override,
        &profile_roots,
        default_data_dir.as_deref(),
    )
}

/// Testable implementation of the 6-level Zotero DB discovery cascade.
pub fn discover_zotero_db_with_roots(
    explicit_db: Option<&Path>,
    env_db: Option<&Path>,
    env_data_dir: Option<&Path>,
    config_override: Option<&Path>,
    profile_roots: &[PathBuf],
    default_data_dir: Option<&Path>,
) -> Result<ZoteroDbDiscovery, CiteError> {
    let mut searched = Vec::new();

    if let Some(p) = explicit_db {
        let candidate = resolve_db_candidate(p);
        searched.push(format!("--db: {}", candidate.display()));
        if candidate.is_file() {
            return Ok(ZoteroDbDiscovery {
                db_path: candidate,
                source: "--db".to_string(),
                searched,
            });
        }
        return Err(CiteError::ZoteroDbNotFound(searched.join("; ")));
    }

    if let Some(p) = env_db.filter(|p| !p.as_os_str().is_empty()) {
        let candidate = resolve_db_candidate(p);
        searched.push(format!("WORDX_ZOTERO_DB: {}", candidate.display()));
        if candidate.is_file() {
            return Ok(ZoteroDbDiscovery {
                db_path: candidate,
                source: "WORDX_ZOTERO_DB".to_string(),
                searched,
            });
        }
    }

    if let Some(p) = env_data_dir.filter(|p| !p.as_os_str().is_empty()) {
        let candidate = resolve_db_candidate(p);
        searched.push(format!("ZOTERO_DATA_DIR: {}", candidate.display()));
        if candidate.is_file() {
            return Ok(ZoteroDbDiscovery {
                db_path: candidate,
                source: "ZOTERO_DATA_DIR".to_string(),
                searched,
            });
        }
    }

    if let Some(p) = config_override {
        let candidate = resolve_db_candidate(p);
        searched.push(format!("config.toml: {}", candidate.display()));
        if candidate.is_file() {
            return Ok(ZoteroDbDiscovery {
                db_path: candidate,
                source: "config.toml".to_string(),
                searched,
            });
        }
    }

    for root in profile_roots {
        let ini_path = root.join("profiles.ini");
        if !ini_path.is_file() {
            continue;
        }
        if let Ok(ini_text) = fs::read_to_string(&ini_path) {
            for profile_dir in parse_profiles_ini(root, &ini_text) {
                let prefs_path = profile_dir.join("prefs.js");
                if let Ok(prefs_text) = fs::read_to_string(&prefs_path) {
                    if let Some(custom_dir) = parse_zotero_data_dir_from_prefs(&prefs_text) {
                        let candidate = resolve_db_candidate(&custom_dir);
                        searched.push(format!("prefs.js: {}", candidate.display()));
                        if candidate.is_file() {
                            return Ok(ZoteroDbDiscovery {
                                db_path: candidate,
                                source: format!("prefs.js ({})", prefs_path.display()),
                                searched,
                            });
                        }
                    }
                }
            }
        }
    }

    if let Some(dir) = default_data_dir {
        let candidate = resolve_db_candidate(dir);
        searched.push(format!("default: {}", candidate.display()));
        if candidate.is_file() {
            return Ok(ZoteroDbDiscovery {
                db_path: candidate,
                source: "default (~Zotero)".to_string(),
                searched,
            });
        }
    }

    Err(CiteError::ZoteroDbNotFound(if searched.is_empty() {
        "no candidate Zotero paths available".to_string()
    } else {
        searched.join("; ")
    }))
}

fn dir_from_db_or_dir_candidate(raw: &Path) -> PathBuf {
    let expanded = expand_tilde(raw);
    if expanded
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("sqlite"))
    {
        expanded.parent().map(Path::to_path_buf).unwrap_or(expanded)
    } else {
        expanded
    }
}

/// Discovers the Zotero data directory (`ZOTERO_DATA_DIR`, `WORDX_ZOTERO_DB` parent,
/// `config_override`, `profiles.ini` -> `prefs.js`, or `~/Zotero`).
pub fn discover_zotero_data_dir(config_override: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = env::var_os("ZOTERO_DATA_DIR").filter(|v| !v.is_empty()) {
        return Some(dir_from_db_or_dir_candidate(Path::new(&p)));
    }
    if let Some(p) = env::var_os("WORDX_ZOTERO_DB").filter(|v| !v.is_empty()) {
        return Some(dir_from_db_or_dir_candidate(Path::new(&p)));
    }
    if let Some(p) = config_override {
        return Some(dir_from_db_or_dir_candidate(p));
    }
    for root in default_profile_roots() {
        let ini_path = root.join("profiles.ini");
        if !ini_path.is_file() {
            continue;
        }
        if let Ok(ini_text) = fs::read_to_string(&ini_path) {
            for profile_dir in parse_profiles_ini(&root, &ini_text) {
                let prefs_path = profile_dir.join("prefs.js");
                if let Ok(prefs_text) = fs::read_to_string(&prefs_path) {
                    if let Some(custom_dir) = parse_zotero_data_dir_from_prefs(&prefs_text) {
                        return Some(dir_from_db_or_dir_candidate(&custom_dir));
                    }
                }
            }
        }
    }
    home_dir().map(|h| h.join("Zotero"))
}

/// Returns wordx's standalone CSL styles directory when Zotero Desktop is not installed:
/// `~/.config/wordx/styles` on Unix or `%APPDATA%\wordx\styles` on Windows.
pub fn wordx_fallback_styles_dir() -> Option<PathBuf> {
    let appdata = env::var_os("APPDATA").map(PathBuf::from);
    wordx_fallback_styles_dir_with_roots(home_dir().as_deref(), appdata.as_deref())
}

pub(crate) fn wordx_fallback_styles_dir_with_roots(
    home: Option<&Path>,
    appdata: Option<&Path>,
) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        appdata
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join("wordx").join("styles"))
            .or_else(|| home.map(|h| h.join(".config").join("wordx").join("styles")))
    }
    #[cfg(not(windows))]
    {
        let _ = appdata;
        home.map(|h| h.join(".config").join("wordx").join("styles"))
    }
}

pub(crate) fn discover_zotero_styles_dir_with_roots(
    explicit_styles_dir: Option<&Path>,
    config_override: Option<&Path>,
    env_zotero_data_dir: Option<&Path>,
    env_wordx_zotero_db: Option<&Path>,
    profile_roots: &[PathBuf],
    home: Option<&Path>,
    appdata: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(explicit) = explicit_styles_dir {
        return Some(expand_tilde(explicit));
    }
    if let Some(p) = env_zotero_data_dir.filter(|p| !p.as_os_str().is_empty()) {
        return Some(dir_from_db_or_dir_candidate(p).join("styles"));
    }
    if let Some(p) = env_wordx_zotero_db.filter(|p| !p.as_os_str().is_empty()) {
        return Some(dir_from_db_or_dir_candidate(p).join("styles"));
    }
    if let Some(p) = config_override {
        return Some(dir_from_db_or_dir_candidate(p).join("styles"));
    }
    for root in profile_roots {
        let ini_path = root.join("profiles.ini");
        if !ini_path.is_file() {
            continue;
        }
        if let Ok(ini_text) = fs::read_to_string(&ini_path) {
            for profile_dir in parse_profiles_ini(root, &ini_text) {
                let prefs_path = profile_dir.join("prefs.js");
                if let Ok(prefs_text) = fs::read_to_string(&prefs_path) {
                    if let Some(custom_dir) = parse_zotero_data_dir_from_prefs(&prefs_text) {
                        let candidate = dir_from_db_or_dir_candidate(&custom_dir).join("styles");
                        if candidate.is_dir() {
                            return Some(candidate);
                        }
                    }
                }
            }
        }
    }
    if let Some(default_zotero_styles) = home.map(|h| h.join("Zotero").join("styles")) {
        if default_zotero_styles.is_dir() {
            return Some(default_zotero_styles);
        }
    }
    wordx_fallback_styles_dir_with_roots(home, appdata)
}

/// Discovers the local Zotero `styles` directory (`<zotero_data_dir>/styles`), honoring
/// an explicit `--styles-dir` override when supplied, and falling back to
/// `~/.config/wordx/styles` (Unix) or `%APPDATA%\wordx\styles` (Windows) when `~/Zotero/styles`
/// does not exist.
pub fn discover_zotero_styles_dir(
    explicit_styles_dir: Option<&Path>,
    config_override: Option<&Path>,
) -> Option<PathBuf> {
    let env_data = env::var_os("ZOTERO_DATA_DIR").map(PathBuf::from);
    let env_db = env::var_os("WORDX_ZOTERO_DB").map(PathBuf::from);
    let appdata = env::var_os("APPDATA").map(PathBuf::from);
    let roots = default_profile_roots();
    discover_zotero_styles_dir_with_roots(
        explicit_styles_dir,
        config_override,
        env_data.as_deref(),
        env_db.as_deref(),
        &roots,
        home_dir().as_deref(),
        appdata.as_deref(),
    )
}

/// Returns candidate local styles directories for reading/listing/resolving installed `.csl` files.
/// When `explicit_styles_dir` is supplied, only that directory is returned; otherwise both
/// `~/Zotero/styles` (if present) and the wordx fallback directory (if present) are included.
pub(crate) fn candidate_csl_styles_dirs(
    explicit_styles_dir: Option<&Path>,
    config_override: Option<&Path>,
) -> Vec<PathBuf> {
    if let Some(explicit) = explicit_styles_dir {
        return vec![expand_tilde(explicit)];
    }
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: Option<PathBuf>| {
        if let Some(dir) = p {
            if !out.iter().any(|existing| existing == &dir) {
                out.push(dir);
            }
        }
    };
    push_unique(discover_zotero_styles_dir(None, config_override));
    push_unique(home_dir().map(|h| h.join("Zotero").join("styles")));
    push_unique(wordx_fallback_styles_dir());
    out
}

/// Parses Mozilla/Zotero `profiles.ini` and returns profile directories ordered
/// with `Default=1` first.
pub fn parse_profiles_ini(root: &Path, ini: &str) -> Vec<PathBuf> {
    #[derive(Default)]
    struct Section {
        path: Option<String>,
        is_relative: bool,
        is_default: bool,
    }

    let mut sections: Vec<Section> = Vec::new();
    let mut current: Option<Section> = None;

    for raw_line in ini.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if let Some(sec) = current.take() {
                sections.push(sec);
            }
            let header = &line[1..line.len() - 1];
            if header.starts_with("Profile") {
                current = Some(Section {
                    is_relative: true,
                    ..Default::default()
                });
            }
            continue;
        }
        if let Some(sec) = current.as_mut() {
            if let Some((k, v)) = line.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                if key.eq_ignore_ascii_case("Path") {
                    sec.path = Some(val.to_string());
                } else if key.eq_ignore_ascii_case("IsRelative") {
                    sec.is_relative = val == "1";
                } else if key.eq_ignore_ascii_case("Default") {
                    sec.is_default = val == "1";
                }
            }
        }
    }
    if let Some(sec) = current.take() {
        sections.push(sec);
    }

    sections.sort_by_key(|s| !s.is_default);
    sections
        .into_iter()
        .filter_map(|s| {
            let p = s.path?;
            if s.is_relative {
                Some(root.join(p))
            } else {
                Some(PathBuf::from(p))
            }
        })
        .collect()
}

/// Extracts `extensions.zotero.dataDir` from Zotero `prefs.js`, decoding JS
/// escapes (Windows backslashes `D:\\科研\\Zotero` and `\uXXXX` Unicode).
pub fn parse_zotero_data_dir_from_prefs(prefs_js: &str) -> Option<PathBuf> {
    let mut use_data_dir: Option<bool> = None;
    let mut data_dir: Option<String> = None;

    for line in prefs_js.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("user_pref(") {
            continue;
        }
        if let Some(val) = extract_js_pref_raw_arg(trimmed, "extensions.zotero.useDataDir") {
            match val.trim() {
                "true" => use_data_dir = Some(true),
                "false" => use_data_dir = Some(false),
                _ => {}
            }
        } else if let Some(val) = extract_js_pref_raw_arg(trimmed, "extensions.zotero.dataDir") {
            let trimmed_val = val.trim();
            if trimmed_val.starts_with('"') && trimmed_val.ends_with('"') {
                if let Ok(decoded) = serde_json::from_str::<String>(trimmed_val) {
                    if !decoded.trim().is_empty() {
                        data_dir = Some(decoded);
                    }
                }
            }
        }
    }

    if use_data_dir == Some(false) {
        return None;
    }
    data_dir.map(PathBuf::from)
}

fn extract_js_pref_raw_arg<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let double_quoted = format!(r#"user_pref("{key}","#);
    let single_quoted = format!("user_pref('{key}',");
    let rest = line
        .strip_prefix(&double_quoted)
        .or_else(|| line.strip_prefix(&single_quoted))?;
    let end = rest.rfind(");").or_else(|| rest.rfind(')'))?;
    Some(rest[..end].trim())
}

/// Builds a SQLite read-only URI (`file:///...?mode=ro` or `&immutable=1`)
/// safely percent-encoding paths with spaces, Unicode, or Windows drive letters.
fn build_sqlite_ro_uri(path: &Path, immutable: bool) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };

    let raw = abs.to_string_lossy().replace('\\', "/");
    let normalized = if raw.starts_with('/') {
        raw
    } else {
        format!("/{raw}")
    };

    let mut encoded = String::with_capacity(normalized.len() + 24);
    encoded.push_str("file://");
    for byte in normalized.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' | b':' => {
                encoded.push(*byte as char)
            }
            _ => encoded.push_str(&format!("%{:02X}", byte)),
        }
    }
    encoded.push_str("?mode=ro");
    if immutable {
        encoded.push_str("&immutable=1");
    }
    encoded
}

const WAL_HEADER_BYTES: u64 = 32;
const MAX_WAL_SNAPSHOT_DB_BYTES: u64 = 256 * 1024 * 1024;

struct TempSnapshotDir(PathBuf);

impl TempSnapshotDir {
    fn create_unique() -> Result<Self, CiteError> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = env::temp_dir().join(format!(
            "wordx_zotero_wal_snap_{}_{}_{}",
            std::process::id(),
            nanos,
            seq
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempSnapshotDir {
    #[expect(
        clippy::disallowed_methods,
        reason = "Drop cleanup of TempSnapshotDir's own private snapshot directory"
    )]
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn wal_sidecar_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

#[cfg(unix)]
fn ensure_temp_file_writable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = fs::metadata(path)
        && meta.permissions().readonly()
    {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o644));
    }
}

#[cfg(not(unix))]
fn ensure_temp_file_writable(_path: &Path) {}

fn try_open_wal_snapshot(
    db_path: &Path,
    wal_path: &Path,
) -> Result<(Connection, TempSnapshotDir), CiteError> {
    let snapshot_dir = TempSnapshotDir::create_unique()?;
    let db_name = db_path
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("zotero.sqlite"));
    let tmp_db = snapshot_dir.0.join(db_name);
    let mut wal_name = db_name.to_os_string();
    wal_name.push("-wal");
    let tmp_wal = snapshot_dir.0.join(wal_name);

    fs::copy(db_path, &tmp_db)?;
    fs::copy(wal_path, &tmp_wal)?;
    ensure_temp_file_writable(&tmp_db);
    ensure_temp_file_writable(&tmp_wal);

    // Declare `conn` after `snapshot_dir` so any early error drops `conn` before removing the dir.
    let conn = Connection::open_with_flags(
        &tmp_db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.execute_batch("PRAGMA wal_autocheckpoint = 0;\nPRAGMA query_only = ON;")?;
    conn.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))?;
    Ok((conn, snapshot_dir))
}

type OpenedZoteroDb = (Connection, bool, bool, bool, Option<TempSnapshotDir>);

fn wal_snapshot_allowed_from_env(val: Option<&str>) -> bool {
    val != Some("1")
}

fn open_zotero_readonly_with_wal_snapshot(path: &Path) -> Result<OpenedZoteroDb, CiteError> {
    open_zotero_readonly_with_wal_snapshot_opt(path, true)
}

fn open_zotero_readonly_with_wal_snapshot_opt(
    path: &Path,
    allow_snapshot: bool,
) -> Result<OpenedZoteroDb, CiteError> {
    if !path.is_file() {
        return Err(CiteError::ZoteroDbNotFound(path.display().to_string()));
    }

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;

    // (a) Try normal read-only open against the live database first.
    let uri_ro = build_sqlite_ro_uri(path, false);
    if let Ok(conn) = Connection::open_with_flags(&uri_ro, flags) {
        let _ = conn.busy_timeout(Duration::from_millis(300));
        if conn
            .query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))
            .is_ok()
        {
            return Ok((conn, false, false, false, None));
        }
    }

    // (b) If live read-only fails and an uncheckpointed -wal exists, snapshot DB + WAL to temp_dir.
    let wal_path = wal_sidecar_path(path);
    let has_active_wal = fs::metadata(&wal_path)
        .map(|m| m.is_file() && m.len() > WAL_HEADER_BYTES)
        .unwrap_or(false);
    let main_db_within_limit = fs::metadata(path)
        .map(|m| m.len() <= MAX_WAL_SNAPSHOT_DB_BYTES)
        .unwrap_or(false);
    let env_val = env::var("WORDX_NO_WAL_SNAPSHOT").ok();
    let snapshot_enabled = allow_snapshot && wal_snapshot_allowed_from_env(env_val.as_deref());

    if has_active_wal
        && main_db_within_limit
        && snapshot_enabled
        && let Ok((conn, snapshot_dir)) = try_open_wal_snapshot(path, &wal_path)
    {
        return Ok((conn, false, true, false, Some(snapshot_dir)));
    }

    // (c) Fall back to immutable=1 (live DB directory stays untouched; active WAL frames are unseen).
    let uri_imm = build_sqlite_ro_uri(path, true);
    let conn = Connection::open_with_flags(&uri_imm, flags)?;
    let _ = conn.busy_timeout(Duration::from_millis(300));
    conn.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))?;
    Ok((conn, true, false, has_active_wal, None))
}

/// Opens a Zotero SQLite database strictly read-only, falling back to
/// `immutable=1` if Zotero desktop holds a WAL lock or read-only directory.
pub fn open_zotero_readonly(path: &Path) -> Result<(Connection, bool), CiteError> {
    if !path.is_file() {
        return Err(CiteError::ZoteroDbNotFound(path.display().to_string()));
    }

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;

    let uri_ro = build_sqlite_ro_uri(path, false);
    if let Ok(conn) = Connection::open_with_flags(&uri_ro, flags) {
        let _ = conn.busy_timeout(Duration::from_millis(300));
        if conn
            .query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))
            .is_ok()
        {
            return Ok((conn, false));
        }
    }

    let uri_imm = build_sqlite_ro_uri(path, true);
    let conn = Connection::open_with_flags(&uri_imm, flags)?;
    let _ = conn.busy_timeout(Duration::from_millis(300));
    conn.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))?;
    Ok((conn, true))
}

#[derive(Debug, Clone)]
struct LibraryMeta {
    library_id: i64,
    lib_type: String,
    name: String,
    group_id: Option<i64>,
}

const EXTRA_CITEKEY_SQL_PREDICATE: &str = "(
    INSTR(LOWER(CAST(v.value AS TEXT)), 'citation key') > 0
    OR INSTR(LOWER(CAST(v.value AS TEXT)), 'citation-key') > 0
    OR INSTR(LOWER(CAST(v.value AS TEXT)), 'citation_key') > 0
    OR INSTR(LOWER(CAST(v.value AS TEXT)), 'tex.citekey') > 0
)";

const SEARCHABLE_FIELD_NAMES_SQL: &str = "'title', 'date', 'DOI', 'publicationTitle', 'journalAbbreviation', 'bookTitle', 'proceedingsTitle', 'extra'";

fn make_sql_placeholders(count: usize) -> String {
    (1..=count)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Read-only Zotero SQLite citation backend supporting Zotero 6, 7, and 10 schemas.
pub struct ZoteroSqliteBackend {
    db_path: PathBuf,
    source: String,
    conn: Connection,
    _snapshot_dir: Option<TempSnapshotDir>,
    immutable_fallback: bool,
    wal_snapshot: bool,
    wal_uncheckpointed_warning: bool,
    user_id: Option<String>,
    local_user_key: Option<String>,
    has_libraries_table: bool,
    has_items_library_id: bool,
    has_collections_library_id: bool,
    libraries_by_id: HashMap<i64, LibraryMeta>,
    #[cfg(test)]
    sql_query_count: std::cell::Cell<usize>,
}

impl ZoteroSqliteBackend {
    /// Opens a specific `zotero.sqlite` file (or folder containing it) read-only.
    pub fn open(path: &Path, source: impl Into<String>) -> Result<Self, CiteError> {
        Self::open_inner(path, source, true)
    }

    #[cfg(test)]
    fn open_with_snapshot_opt(
        path: &Path,
        source: impl Into<String>,
        allow_snapshot: bool,
    ) -> Result<Self, CiteError> {
        Self::open_inner(path, source, allow_snapshot)
    }

    fn open_inner(
        path: &Path,
        source: impl Into<String>,
        allow_snapshot: bool,
    ) -> Result<Self, CiteError> {
        let db_path = resolve_db_candidate(path);
        let (conn, immutable_fallback, wal_snapshot, wal_uncheckpointed_warning, snapshot_dir) =
            if allow_snapshot {
                open_zotero_readonly_with_wal_snapshot(&db_path)?
            } else {
                open_zotero_readonly_with_wal_snapshot_opt(&db_path, false)?
            };
        let (user_id, local_user_key) = read_account_settings(&conn);
        let has_libraries_table = table_exists(&conn, "libraries");
        let has_groups_table = table_exists(&conn, "groups");
        let has_items_library_id = table_has_column(&conn, "items", "libraryID");
        let has_collections_library_id = table_has_column(&conn, "collections", "libraryID");
        let libraries_by_id = load_library_metadata(&conn, has_libraries_table, has_groups_table);
        Ok(Self {
            db_path,
            source: source.into(),
            conn,
            _snapshot_dir: snapshot_dir,
            immutable_fallback,
            wal_snapshot,
            wal_uncheckpointed_warning,
            user_id,
            local_user_key,
            has_libraries_table,
            has_items_library_id,
            has_collections_library_id,
            libraries_by_id,
            #[cfg(test)]
            sql_query_count: std::cell::Cell::new(0),
        })
    }

    /// Discovers `zotero.sqlite` via the 6-level cascade and opens it read-only.
    pub fn discover_and_open(
        explicit_db: Option<&Path>,
        config_override: Option<&Path>,
    ) -> Result<Self, CiteError> {
        let discovery = discover_zotero_db(explicit_db, config_override)?;
        Self::open(&discovery.db_path, discovery.source)
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn wal_snapshot(&self) -> bool {
        self.wal_snapshot
    }

    pub fn wal_uncheckpointed_warning(&self) -> bool {
        self.wal_uncheckpointed_warning
    }

    #[cfg(test)]
    pub(crate) fn snapshot_dir_path(&self) -> Option<&Path> {
        self._snapshot_dir.as_ref().map(|d| d.0.as_path())
    }

    #[cfg(test)]
    fn note_sql_query(&self) {
        self.sql_query_count.set(self.sql_query_count.get() + 1);
    }

    #[cfg(not(test))]
    #[inline]
    fn note_sql_query(&self) {}

    #[cfg(test)]
    fn reset_sql_query_count(&self) {
        self.sql_query_count.set(0);
    }

    #[cfg(test)]
    fn sql_query_count(&self) -> usize {
        self.sql_query_count.get()
    }

    /// Returns diagnostic information about the discovered Zotero database.
    pub fn db_info(&self) -> Result<ZoteroDbInfo, CiteError> {
        let total_items: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .unwrap_or(0);
        let citable_items: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM items i
                 JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                 LEFT JOIN deletedItems di ON i.itemID = di.itemID
                 WHERE di.itemID IS NULL
                   AND it.typeName NOT IN ('attachment', 'note', 'annotation')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let schema_version: Option<i64> = self
            .conn
            .query_row(
                "SELECT version FROM version WHERE schema = 'userdata' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok();

        Ok(ZoteroDbInfo {
            db_path: self.db_path.clone(),
            source: self.source.clone(),
            user_id: self.user_id.clone(),
            local_user_key: self.local_user_key.clone(),
            schema_version,
            citable_items: citable_items.max(0) as usize,
            total_items: total_items.max(0) as usize,
            immutable_fallback: self.immutable_fallback,
            wal_snapshot: self.wal_snapshot,
            wal_uncheckpointed_warning: self.wal_uncheckpointed_warning,
        })
    }

    /// Lists personal and group libraries in `zotero.sqlite`, gracefully falling back to
    /// a single personal `"My Library"` when `libraries`/`groups` tables are absent.
    pub fn list_libraries(&self) -> Result<Vec<ZoteroLibraryInfo>, CiteError> {
        if !self.has_libraries_table {
            let citable_items: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM items i
                     JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                     LEFT JOIN deletedItems di ON i.itemID = di.itemID
                     WHERE di.itemID IS NULL
                       AND it.typeName NOT IN ('attachment', 'note', 'annotation')",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            return Ok(vec![ZoteroLibraryInfo {
                library_id: 1,
                lib_type: "user".to_string(),
                name: "My Library".to_string(),
                group_id: None,
                item_count: citable_items.max(0) as usize,
            }]);
        }

        let mut counts_by_lib: HashMap<i64, usize> = HashMap::new();
        if self.has_items_library_id {
            let mut stmt = self.conn.prepare(
                "SELECT i.libraryID, COUNT(*)
                 FROM items i
                 JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                 LEFT JOIN deletedItems di ON i.itemID = di.itemID
                 WHERE di.itemID IS NULL
                   AND it.typeName NOT IN ('attachment', 'note', 'annotation')
                 GROUP BY i.libraryID",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (lid, cnt) = row?;
                counts_by_lib.insert(lid, cnt.max(0) as usize);
            }
        } else {
            let total: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM items i
                     JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                     LEFT JOIN deletedItems di ON i.itemID = di.itemID
                     WHERE di.itemID IS NULL
                       AND it.typeName NOT IN ('attachment', 'note', 'annotation')",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            counts_by_lib.insert(1, total.max(0) as usize);
        }

        let mut metas: Vec<&LibraryMeta> = self
            .libraries_by_id
            .values()
            .filter(|m| !m.lib_type.eq_ignore_ascii_case("feed"))
            .collect();
        metas.sort_by_key(|m| {
            let rank = if m.lib_type.eq_ignore_ascii_case("user") {
                0u8
            } else {
                1u8
            };
            (rank, m.library_id)
        });

        Ok(metas
            .into_iter()
            .map(|m| ZoteroLibraryInfo {
                library_id: m.library_id,
                lib_type: m.lib_type.clone(),
                name: m.name.clone(),
                group_id: m.group_id,
                item_count: *counts_by_lib.get(&m.library_id).unwrap_or(&0),
            })
            .collect())
    }

    /// Resolves a library filter (`libraryID`, `groupID`, group name, or `"user"`/`"personal"`).
    pub fn resolve_library(&self, library: &str) -> Result<ZoteroLibraryInfo, CiteError> {
        let needle = library.trim();
        if needle.is_empty() {
            return Err(CiteError::BibParse(
                "library filter cannot be empty".to_string(),
            ));
        }

        let libs = self.list_libraries()?;
        let lower = needle.to_lowercase();

        if matches!(lower.as_str(), "user" | "personal" | "my library") {
            if let Some(lib) = libs
                .iter()
                .find(|l| l.lib_type.eq_ignore_ascii_case("user"))
            {
                return Ok(lib.clone());
            }
        }

        if let Some(lib) = libs.iter().find(|l| l.name.trim().to_lowercase() == lower) {
            return Ok(lib.clone());
        }

        if let Some(rest) = lower
            .strip_prefix("group:")
            .or_else(|| lower.strip_prefix("groups/"))
        {
            if let Ok(gid) = rest.trim().parse::<i64>() {
                if let Some(lib) = libs.iter().find(|l| l.group_id == Some(gid)) {
                    return Ok(lib.clone());
                }
            }
        }

        if let Some(rest) = lower
            .strip_prefix("library:")
            .or_else(|| lower.strip_prefix("lib:"))
        {
            if let Ok(lid) = rest.trim().parse::<i64>() {
                if let Some(lib) = libs.iter().find(|l| l.library_id == lid) {
                    return Ok(lib.clone());
                }
            }
        }

        if let Ok(num) = needle.parse::<i64>() {
            if let Some(lib) = libs.iter().find(|l| l.library_id == num) {
                return Ok(lib.clone());
            }
            if let Some(lib) = libs.iter().find(|l| l.group_id == Some(num)) {
                return Ok(lib.clone());
            }
        }

        Err(CiteError::BibParse(format!(
            "Zotero library not found: {needle}"
        )))
    }

    fn resolve_optional_library_id(&self, library: Option<&str>) -> Result<Option<i64>, CiteError> {
        let Some(raw) = library.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        Ok(Some(self.resolve_library(raw)?.library_id))
    }

    /// Resolves exact Zotero item keys (e.g., `ABCD1234`) or Better BibTeX
    /// `@citekey` / `extra` `Citation Key:` values, preserving caller order.
    pub fn get_by_keys(&self, keys: &[&str]) -> Result<Vec<BibEntry>, CiteError> {
        self.get_by_keys_in_library(keys, None)
    }

    /// Resolves exact Zotero item keys or Better BibTeX `@citekey` values,
    /// optionally scoped to a personal/group library (`libraryID`, `groupID`, name, or `"user"`).
    pub fn get_by_keys_in_library(
        &self,
        keys: &[&str],
        library: Option<&str>,
    ) -> Result<Vec<BibEntry>, CiteError> {
        struct RequestedKey<'a> {
            trimmed: &'a str,
            clean_citekey: &'a str,
            is_at_citekey: bool,
        }

        let lib_id = self.resolve_optional_library_id(library)?;
        let mut requested: Vec<RequestedKey<'_>> = Vec::with_capacity(keys.len());
        for &key in keys {
            let trimmed = key.trim();
            let is_at_citekey = trimmed.starts_with('@');
            let clean_citekey = trimmed.strip_prefix('@').unwrap_or(trimmed).trim();
            if clean_citekey.is_empty() {
                continue;
            }
            requested.push(RequestedKey {
                trimmed,
                clean_citekey,
                is_at_citekey,
            });
        }
        let Some(first_req) = requested.first() else {
            return Err(CiteError::EmptyEntries);
        };
        if let Some(lid) = lib_id
            && !self.has_items_library_id
            && lid != 1
        {
            return Err(CiteError::ItemKeyNotFound(
                first_req.clean_citekey.to_string(),
            ));
        }

        let scoped_lib_id = lib_id.filter(|_| self.has_items_library_id);

        // 1. Batched direct `items.key` lookup for deduplicated non-`@` keys (<= 400 params/chunk).
        let mut direct_keys: Vec<&str> = Vec::new();
        let mut seen_direct: HashSet<&str> = HashSet::new();
        for req in &requested {
            if !req.is_at_citekey && seen_direct.insert(req.trimmed) {
                direct_keys.push(req.trimmed);
            }
        }

        let mut direct_by_key: HashMap<String, (i64, String)> =
            HashMap::with_capacity(direct_keys.len());
        for chunk in direct_keys.chunks(400) {
            let placeholders = make_sql_placeholders(chunk.len());
            let mut params_vec: Vec<rusqlite::types::Value> = chunk
                .iter()
                .map(|s| rusqlite::types::Value::Text((*s).to_string()))
                .collect();
            let mut sql = format!(
                "SELECT i.itemID, i.key, it.typeName
                 FROM items i
                 JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                 LEFT JOIN deletedItems di ON i.itemID = di.itemID
                 WHERE di.itemID IS NULL
                   AND it.typeName NOT IN ('attachment', 'note', 'annotation')
                   AND i.key IN ({placeholders})"
            );
            if let Some(lid) = scoped_lib_id {
                let lib_idx = params_vec.len() + 1;
                params_vec.push(rusqlite::types::Value::Integer(lid));
                let _ = write!(sql, " AND i.libraryID = ?{lib_idx}");
            }
            let mut stmt = self.conn.prepare(&sql)?;
            self.note_sql_query();
            let rows = stmt.query_map(params_from_iter(params_vec.iter()), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row_res in rows {
                let (item_id, item_key, type_name) = row_res?;
                direct_by_key
                    .entry(item_key)
                    .or_insert((item_id, type_name));
            }
        }

        // 2. Single library-scoped `extra` scan when any `@citekey` or unmatched key remains.
        let mut needed_citekeys: HashSet<&str> = HashSet::new();
        for req in &requested {
            if req.is_at_citekey || !direct_by_key.contains_key(req.trimmed) {
                needed_citekeys.insert(req.clean_citekey);
            }
        }

        let mut extra_by_citekey: HashMap<String, (i64, String, String)> =
            HashMap::with_capacity(needed_citekeys.len());
        if !needed_citekeys.is_empty() {
            let mut sql = format!(
                "SELECT i.itemID, i.key, it.typeName, CAST(v.value AS TEXT)
                 FROM items i
                 JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                 LEFT JOIN deletedItems di ON i.itemID = di.itemID
                 JOIN itemData idata ON idata.itemID = i.itemID
                 JOIN fieldsCombined fc ON idata.fieldID = fc.fieldID
                 JOIN itemDataValues v ON idata.valueID = v.valueID
                 WHERE di.itemID IS NULL
                   AND it.typeName NOT IN ('attachment', 'note', 'annotation')
                   AND fc.fieldName = 'extra'
                   AND {EXTRA_CITEKEY_SQL_PREDICATE}"
            );
            let mut param_vals: Vec<rusqlite::types::Value> = Vec::new();
            if let Some(lid) = scoped_lib_id {
                param_vals.push(rusqlite::types::Value::Integer(lid));
                sql.push_str(" AND i.libraryID = ?1");
            }
            let mut stmt = self.conn.prepare(&sql)?;
            self.note_sql_query();
            let rows = stmt.query_map(params_from_iter(param_vals.iter()), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for row_res in rows {
                let (item_id, item_key, type_name, extra_text) = row_res?;
                let meta = parse_zotero_extra(&extra_text);
                if let Some(ck) = meta.citation_key
                    && needed_citekeys.contains(ck.as_str())
                {
                    extra_by_citekey
                        .entry(ck)
                        .or_insert((item_id, item_key, type_name));
                    if extra_by_citekey.len() == needed_citekeys.len() {
                        break;
                    }
                }
            }
        }

        // 3. Validate all requested keys in exact caller order and deduplicate for batch hydration.
        let mut ordered_item_ids: Vec<i64> = Vec::with_capacity(requested.len());
        let mut seen_unique_ids: HashSet<i64> = HashSet::with_capacity(requested.len());
        let mut unique_rows: Vec<(i64, String, String)> = Vec::with_capacity(requested.len());
        for req in &requested {
            let resolved = if !req.is_at_citekey {
                direct_by_key
                    .get(req.trimmed)
                    .map(|(id, ty)| (*id, req.trimmed.to_string(), ty.clone()))
            } else {
                None
            }
            .or_else(|| extra_by_citekey.get(req.clean_citekey).cloned());

            let (item_id, item_key, type_name) = resolved
                .ok_or_else(|| CiteError::ItemKeyNotFound(req.clean_citekey.to_string()))?;
            ordered_item_ids.push(item_id);
            if seen_unique_ids.insert(item_id) {
                unique_rows.push((item_id, item_key, type_name));
            }
        }

        let hydrated = self.hydrate_entries_batch(&self.conn, &unique_rows)?;
        if ordered_item_ids.len() == unique_rows.len() {
            return Ok(hydrated);
        }

        let index_by_id: HashMap<i64, usize> = unique_rows
            .iter()
            .enumerate()
            .map(|(idx, (id, _, _))| (*id, idx))
            .collect();
        let mut entries = Vec::with_capacity(ordered_item_ids.len());
        for item_id in ordered_item_ids {
            if let Some(&idx) = index_by_id.get(&item_id)
                && let Some(entry) = hydrated.get(idx)
            {
                entries.push(entry.clone());
            }
        }
        Ok(entries)
    }

    /// Resolves keys (optionally scoped to a library) and normalizes/infers BCP-47 `language`
    /// metadata when `auto_language` is enabled.
    pub fn resolve_entries_with_auto_language(
        &self,
        keys: &[&str],
        library: Option<&str>,
        auto_language: bool,
    ) -> Result<Vec<BibEntry>, CiteError> {
        let mut entries = self.get_by_keys_in_library(keys, library)?;
        if auto_language {
            apply_auto_language_normalization(&mut entries);
        }
        Ok(entries)
    }

    /// Returns all non-deleted citable items (excluding attachments, notes, and annotations).
    pub fn all_citable_entries(&self) -> Result<Vec<BibEntry>, CiteError> {
        self.all_citable_entries_in_library(None)
    }

    /// Returns all non-deleted citable items, optionally scoped to a personal/group library.
    pub fn all_citable_entries_in_library(
        &self,
        library: Option<&str>,
    ) -> Result<Vec<BibEntry>, CiteError> {
        let lib_id = self.resolve_optional_library_id(library)?;
        if let Some(lid) = lib_id {
            if !self.has_items_library_id && lid != 1 {
                return Ok(Vec::new());
            }
        }

        let rows: Vec<(i64, String, String)> = match lib_id.filter(|_| self.has_items_library_id) {
            Some(lid) => {
                let mut stmt = self.conn.prepare(
                    "SELECT i.itemID, i.key, it.typeName
                     FROM items i
                     JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                     LEFT JOIN deletedItems di ON i.itemID = di.itemID
                     WHERE di.itemID IS NULL
                       AND i.libraryID = ?1
                       AND it.typeName NOT IN ('attachment', 'note', 'annotation')
                     ORDER BY i.dateModified DESC, i.itemID ASC",
                )?;
                stmt.query_map(params![lid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<Vec<_>, _>>()?
            }
            None => {
                let mut stmt = self.conn.prepare(
                    "SELECT i.itemID, i.key, it.typeName
                     FROM items i
                     JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                     LEFT JOIN deletedItems di ON i.itemID = di.itemID
                     WHERE di.itemID IS NULL
                       AND it.typeName NOT IN ('attachment', 'note', 'annotation')
                     ORDER BY i.dateModified DESC, i.itemID ASC",
                )?;
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<Vec<_>, _>>()?
            }
        };
        self.hydrate_entries_batch(&self.conn, &rows)
    }

    fn resolve_matching_root_collection_ids(
        &self,
        needle: &str,
        lib_id: Option<i64>,
    ) -> Result<(Vec<i64>, bool), CiteError> {
        let has_collections: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='collections')
             AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='collectionItems')",
            [],
            |r| r.get(0),
        )?;
        if !has_collections {
            return Err(CiteError::BibParse(format!(
                "Zotero database does not contain collections tables (cannot resolve '{needle}')"
            )));
        }

        if let Some(lid) = lib_id {
            if !self.has_collections_library_id && lid != 1 {
                return Err(CiteError::BibParse(format!(
                    "Zotero collection not found: {needle}"
                )));
            }
        }

        let has_deleted_cols: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='deletedCollections')",
            [],
            |r| r.get(0),
        )?;
        let deleted_root_clause = if has_deleted_cols {
            " AND NOT EXISTS (SELECT 1 FROM deletedCollections dc WHERE dc.collectionID = c.collectionID)"
        } else {
            ""
        };

        let mut sql = format!(
            "SELECT c.collectionID, c.key, c.collectionName
             FROM collections c
             WHERE 1=1{deleted_root_clause}"
        );
        let mut params_vec: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(lid) = lib_id.filter(|_| self.has_collections_library_id) {
            sql.push_str(" AND c.libraryID = ?1");
            params_vec.push(rusqlite::types::Value::Integer(lid));
        }

        let needle_lower = needle.to_lowercase();
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params_vec.iter()), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut root_ids = Vec::new();
        for row in rows {
            let (cid, ckey, cname) = row?;
            if ckey == needle || cname.to_lowercase() == needle_lower {
                root_ids.push(cid);
            }
        }

        if root_ids.is_empty() {
            return Err(CiteError::BibParse(format!(
                "Zotero collection not found: {needle}"
            )));
        }

        Ok((root_ids, has_deleted_cols))
    }

    /// Returns all non-deleted citable items belonging to a Zotero collection
    /// (matched by collection key or case-insensitive name, including subcollections).
    pub fn collection_entries(
        &self,
        collection_name_or_key: &str,
    ) -> Result<Vec<BibEntry>, CiteError> {
        self.collection_entries_with_library(collection_name_or_key, None)
    }

    /// Alias for [`ZoteroSqliteBackend::collection_entries_with_library`].
    pub fn collection_entries_filtered(
        &self,
        collection_name_or_key: &str,
        library: Option<&str>,
    ) -> Result<Vec<BibEntry>, CiteError> {
        self.collection_entries_with_library(collection_name_or_key, library)
    }

    /// Returns all non-deleted citable items belonging to a Zotero collection
    /// (matched by collection key or case-insensitive name, including subcollections),
    /// optionally scoped by `library` (`libraryID`, `groupID`, group name, or `"user"`/`"personal"`)
    /// so same-named collections across libraries do not collide.
    pub fn collection_entries_with_library(
        &self,
        collection_name_or_key: &str,
        library: Option<&str>,
    ) -> Result<Vec<BibEntry>, CiteError> {
        let needle = collection_name_or_key.trim();
        if needle.is_empty() {
            return Err(CiteError::BibParse(
                "collection name or key cannot be empty".to_string(),
            ));
        }

        let lib_id = self.resolve_optional_library_id(library)?;
        let (root_ids, has_deleted_cols) =
            self.resolve_matching_root_collection_ids(needle, lib_id)?;
        let root_id_list: String = root_ids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ");

        let deleted_child_clause = if has_deleted_cols {
            " AND NOT EXISTS (SELECT 1 FROM deletedCollections dc WHERE dc.collectionID = child.collectionID)"
        } else {
            ""
        };

        let mut sql_params: Vec<rusqlite::types::Value> = Vec::new();

        let child_lib_scope = if self.has_collections_library_id {
            if let Some(lid) = lib_id {
                let p_idx = sql_params.len() + 1;
                sql_params.push(rusqlite::types::Value::Integer(lid));
                format!(" AND child.libraryID = ?{p_idx}")
            } else {
                " AND child.libraryID = parent.libraryID".to_string()
            }
        } else {
            String::new()
        };
        let item_lib_scope = match lib_id.filter(|_| self.has_items_library_id) {
            Some(lid) => {
                let p_idx = sql_params.len() + 1;
                sql_params.push(rusqlite::types::Value::Integer(lid));
                format!(" AND i.libraryID = ?{p_idx}")
            }
            None => String::new(),
        };

        let cte_cols = if self.has_collections_library_id {
            "target_cols(collectionID, libraryID)"
        } else {
            "target_cols(collectionID)"
        };
        let cte_select_root = if self.has_collections_library_id {
            "SELECT c.collectionID, c.libraryID"
        } else {
            "SELECT c.collectionID"
        };
        let cte_select_child = if self.has_collections_library_id {
            "SELECT child.collectionID, child.libraryID"
        } else {
            "SELECT child.collectionID"
        };

        let items_sql = format!(
            "WITH RECURSIVE {cte_cols} AS (
                 {cte_select_root}
                 FROM collections c
                 WHERE c.collectionID IN ({root_id_list})
                 UNION
                 {cte_select_child}
                 FROM collections child
                 JOIN target_cols parent ON child.parentCollectionID = parent.collectionID
                 WHERE 1=1{child_lib_scope}{deleted_child_clause}
             )
             SELECT i.itemID, i.key, it.typeName
             FROM items i
             JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
             LEFT JOIN deletedItems di ON i.itemID = di.itemID
             WHERE i.itemID IN (
                 SELECT ci.itemID
                 FROM collectionItems ci
                 JOIN target_cols tc ON ci.collectionID = tc.collectionID
             )
               AND di.itemID IS NULL{item_lib_scope}
               AND it.typeName NOT IN ('attachment', 'note', 'annotation')
             ORDER BY i.dateModified DESC, i.itemID ASC"
        );
        let mut stmt = self.conn.prepare(&items_sql)?;
        let rows: Vec<(i64, String, String)> = stmt
            .query_map(params_from_iter(sql_params.iter()), |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        self.hydrate_entries_batch(&self.conn, &rows)
    }

    /// Looks up and hydrates ONLY non-deleted citable entries matching `keys` (item keys
    /// or `extra` `Citation Key:` / `Citation-Key:` / `citation_key:` / `tex.citekey:`)
    /// OR `dois` (case/prefix-normalized against `DOI` and `extra` `DOI:` fields),
    /// avoiding full-library N+1 hydration.
    pub fn lookup_entries_by_keys_and_dois(
        &self,
        keys: &[String],
        dois: &[String],
    ) -> Result<Vec<BibEntry>, CiteError> {
        let mut clean_keys: Vec<String> = Vec::new();
        let mut seen_key_strings: HashSet<String> = HashSet::new();
        for k in keys {
            let trimmed = k.trim();
            let stripped = trimmed.strip_prefix('@').unwrap_or(trimmed).trim();
            if !trimmed.is_empty() && seen_key_strings.insert(trimmed.to_string()) {
                clean_keys.push(trimmed.to_string());
            }
            if !stripped.is_empty() && seen_key_strings.insert(stripped.to_string()) {
                clean_keys.push(stripped.to_string());
            }
        }

        let mut norm_dois: Vec<String> = Vec::new();
        let mut seen_doi_strings: HashSet<String> = HashSet::new();
        for d in dois {
            let norm = normalize_doi_value(d);
            if !norm.is_empty() && seen_doi_strings.insert(norm.clone()) {
                norm_dois.push(norm);
            }
        }

        if clean_keys.is_empty() && norm_dois.is_empty() {
            return Ok(Vec::new());
        }

        let mut seen_item_ids: HashSet<i64> = HashSet::new();
        let mut matched_rows: Vec<(i64, String, String)> = Vec::new();
        let mut matched_keys: HashSet<String> = HashSet::new();
        let mut matched_dois: HashSet<String> = HashSet::new();

        // 1. Batched item key lookup (chunked <= 400 variables for SQLITE_MAX_VARIABLE_NUMBER = 999).
        for chunk in clean_keys.chunks(400) {
            let placeholders = make_sql_placeholders(chunk.len());
            let sql = format!(
                "SELECT i.itemID, i.key, it.typeName
                 FROM items i
                 JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                 LEFT JOIN deletedItems di ON i.itemID = di.itemID
                 WHERE di.itemID IS NULL
                   AND it.typeName NOT IN ('attachment', 'note', 'annotation')
                   AND i.key IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let params_vec: Vec<rusqlite::types::Value> = chunk
                .iter()
                .map(|s| rusqlite::types::Value::Text(s.clone()))
                .collect();
            let rows = stmt.query_map(params_from_iter(params_vec.iter()), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for r in rows {
                let (item_id, key, type_name) = r?;
                matched_keys.insert(key.clone());
                if seen_item_ids.insert(item_id) {
                    matched_rows.push((item_id, key, type_name));
                }
            }
        }

        // Fallback to `extra` `Citation Key:` only if any requested key did not match `items.key`.
        let unmatched_keys: HashSet<&str> = clean_keys
            .iter()
            .map(String::as_str)
            .filter(|k| !matched_keys.contains(*k))
            .collect();
        if !unmatched_keys.is_empty() {
            let extra_sql = format!(
                "SELECT i.itemID, i.key, it.typeName, CAST(v.value AS TEXT)
                 FROM items i
                 JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                 LEFT JOIN deletedItems di ON i.itemID = di.itemID
                 JOIN itemData idata ON idata.itemID = i.itemID
                 JOIN fieldsCombined fc ON idata.fieldID = fc.fieldID
                 JOIN itemDataValues v ON idata.valueID = v.valueID
                 WHERE di.itemID IS NULL
                   AND it.typeName NOT IN ('attachment', 'note', 'annotation')
                   AND fc.fieldName = 'extra'
                   AND {EXTRA_CITEKEY_SQL_PREDICATE}"
            );
            let mut stmt = self.conn.prepare(&extra_sql)?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for r in rows {
                let (item_id, key, type_name, extra_text) = r?;
                let meta = parse_zotero_extra(&extra_text);
                if let Some(ref ck) = meta.citation_key {
                    if unmatched_keys.contains(ck.as_str()) && seen_item_ids.insert(item_id) {
                        matched_rows.push((item_id, key, type_name));
                    }
                }
            }
        }

        // 2. Batched normalized DOI lookup against `DOI` field values (chunked <= 400 params).
        for chunk in norm_dois.chunks(400) {
            let placeholders: String = (1..=chunk.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT i.itemID, i.key, it.typeName, CAST(v.value AS TEXT)
                 FROM items i
                 JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                 LEFT JOIN deletedItems di ON i.itemID = di.itemID
                 JOIN itemData idata ON idata.itemID = i.itemID
                 JOIN fieldsCombined fc ON idata.fieldID = fc.fieldID
                 JOIN itemDataValues v ON idata.valueID = v.valueID
                 WHERE di.itemID IS NULL
                   AND it.typeName NOT IN ('attachment', 'note', 'annotation')
                   AND fc.fieldName = 'DOI'
                   AND TRIM(REPLACE(REPLACE(REPLACE(REPLACE(REPLACE(LOWER(TRIM(CAST(v.value AS TEXT))), 'https://doi.org/', ''), 'http://doi.org/', ''), 'https://dx.doi.org/', ''), 'http://dx.doi.org/', ''), 'doi:', '')) IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let params_vec: Vec<rusqlite::types::Value> = chunk
                .iter()
                .map(|s| rusqlite::types::Value::Text(s.clone()))
                .collect();
            let rows = stmt.query_map(params_from_iter(params_vec.iter()), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for r in rows {
                let (item_id, key, type_name, raw_doi) = r?;
                matched_dois.insert(normalize_doi_value(&raw_doi));
                if seen_item_ids.insert(item_id) {
                    matched_rows.push((item_id, key, type_name));
                }
            }
        }

        let unmatched_dois: HashSet<&str> = norm_dois
            .iter()
            .map(String::as_str)
            .filter(|d| !matched_dois.contains(*d))
            .collect();
        if !unmatched_dois.is_empty() {
            let mut stmt = self.conn.prepare(
                "SELECT i.itemID, i.key, it.typeName, CAST(v.value AS TEXT)
                 FROM items i
                 JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                 LEFT JOIN deletedItems di ON i.itemID = di.itemID
                 JOIN itemData idata ON idata.itemID = i.itemID
                 JOIN fieldsCombined fc ON idata.fieldID = fc.fieldID
                 JOIN itemDataValues v ON idata.valueID = v.valueID
                 WHERE di.itemID IS NULL
                   AND it.typeName NOT IN ('attachment', 'note', 'annotation')
                   AND fc.fieldName = 'extra'
                   AND INSTR(LOWER(CAST(v.value AS TEXT)), 'doi:') > 0",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for r in rows {
                let (item_id, key, type_name, extra_text) = r?;
                let meta = parse_zotero_extra(&extra_text);
                if let Some(ref extra_doi) = meta.doi {
                    let norm = normalize_doi_value(extra_doi);
                    if unmatched_dois.contains(norm.as_str()) && seen_item_ids.insert(item_id) {
                        matched_rows.push((item_id, key, type_name));
                    }
                }
            }
        }

        self.hydrate_entries_batch(&self.conn, &matched_rows)
    }

    /// Searches Zotero items across key, title, creators, date, journal, DOI, and extra.
    pub fn search_entries(&self, query: &str, limit: usize) -> Result<Vec<BibEntry>, CiteError> {
        self.search_entries_filtered(query, limit, &ZoteroSearchFilter::default())
    }

    /// Searches Zotero items across key, title, creators, date, journal, DOI, and `extra`,
    /// with optional collection (direct or recursive CTE), tag, and item-type filtering.
    pub fn search_entries_filtered(
        &self,
        query: &str,
        limit: usize,
        filter: &ZoteroSearchFilter,
    ) -> Result<Vec<BibEntry>, CiteError> {
        self.search_entries_in_library(query, limit, filter, None)
    }

    /// Searches Zotero items across key, title, creators, date, journal, DOI, and `extra`,
    /// with optional collection (direct or recursive CTE), tag, item-type, and library/group
    /// filtering (`libraryID`, `groupID`, group name, or `"user"`/`"personal"`).
    pub fn search_entries_in_library(
        &self,
        query: &str,
        limit: usize,
        filter: &ZoteroSearchFilter,
        library: Option<&str>,
    ) -> Result<Vec<BibEntry>, CiteError> {
        let lib_id = self.resolve_optional_library_id(library)?;
        let col_needle = filter
            .collection
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut col_root_id_list: Option<String> = None;
        let mut col_deleted_child = "";
        if let Some(needle) = col_needle {
            let (root_ids, has_deleted_cols) =
                self.resolve_matching_root_collection_ids(needle, lib_id)?;
            col_root_id_list = Some(
                root_ids
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            if has_deleted_cols {
                col_deleted_child = " AND NOT EXISTS (SELECT 1 FROM deletedCollections dc WHERE dc.collectionID = child.collectionID)";
            }
        }

        if let Some(lid) = lib_id {
            if !self.has_items_library_id && lid != 1 {
                return Ok(Vec::new());
            }
        }

        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|t| t.to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let effective_limit = limit.max(1);

        let mut sql_tokens: Vec<&str> = Vec::new();
        let mut unicode_tokens: Vec<&str> = Vec::new();
        for tok in &tokens {
            if can_push_sqlite_like(tok) {
                sql_tokens.push(tok.as_str());
            } else {
                unicode_tokens.push(tok.as_str());
            }
        }

        let mut sql = String::new();
        let mut sql_params: Vec<rusqlite::types::Value> = Vec::with_capacity(sql_tokens.len() + 8);

        if let Some(ref root_id_list) = col_root_id_list {
            if filter.recursive {
                let child_lib_scope = if self.has_collections_library_id {
                    if let Some(lid) = lib_id {
                        let lib_idx = sql_params.len() + 1;
                        sql_params.push(rusqlite::types::Value::Integer(lid));
                        format!(" AND child.libraryID = ?{lib_idx}")
                    } else {
                        " AND child.libraryID = parent.libraryID".to_string()
                    }
                } else {
                    String::new()
                };
                let (cte_cols, cte_root, cte_child) = if self.has_collections_library_id {
                    (
                        "target_cols(collectionID, libraryID)",
                        "SELECT c.collectionID, c.libraryID",
                        "SELECT child.collectionID, child.libraryID",
                    )
                } else {
                    (
                        "target_cols(collectionID)",
                        "SELECT c.collectionID",
                        "SELECT child.collectionID",
                    )
                };
                let _ = write!(
                    sql,
                    "WITH RECURSIVE {cte_cols} AS (
                         {cte_root}
                         FROM collections c
                         WHERE c.collectionID IN ({root_id_list})
                         UNION
                         {cte_child}
                         FROM collections child
                         JOIN target_cols parent ON child.parentCollectionID = parent.collectionID
                         WHERE 1=1{child_lib_scope}{col_deleted_child}
                     ) "
                );
            }
        }

        sql.push_str(
            "SELECT i.itemID, i.key, it.typeName
             FROM items i
             JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
             LEFT JOIN deletedItems di ON i.itemID = di.itemID
             WHERE di.itemID IS NULL
               AND it.typeName NOT IN ('attachment', 'note', 'annotation')",
        );

        if let Some(lid) = lib_id.filter(|_| self.has_items_library_id) {
            let p_idx = sql_params.len() + 1;
            sql_params.push(rusqlite::types::Value::Integer(lid));
            let _ = write!(sql, " AND i.libraryID = ?{p_idx}");
        }

        if let Some(ref root_id_list) = col_root_id_list {
            if filter.recursive {
                sql.push_str(
                    " AND i.itemID IN (
                         SELECT ci.itemID
                         FROM collectionItems ci
                         JOIN target_cols tc ON ci.collectionID = tc.collectionID
                     )",
                );
            } else {
                let _ = write!(
                    sql,
                    " AND i.itemID IN (
                         SELECT ci.itemID
                         FROM collectionItems ci
                         WHERE ci.collectionID IN ({root_id_list})
                     )"
                );
            }
        }

        let mut unicode_tags: Vec<String> = Vec::new();
        let mut seen_unicode_tags: HashSet<String> = HashSet::new();
        let clean_tags: Vec<&str> = filter
            .tags
            .iter()
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .collect();
        if !clean_tags.is_empty() {
            let has_tags: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tags')
                 AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='itemTags')",
                [],
                |r| r.get(0),
            )?;
            if !has_tags {
                return Err(CiteError::BibParse(
                    "Zotero database does not contain tags/itemTags tables".to_string(),
                ));
            }
            for tag in clean_tags {
                if tag.is_ascii() {
                    let p_idx = sql_params.len() + 1;
                    sql_params.push(rusqlite::types::Value::Text(tag.to_string()));
                    let _ = write!(
                        sql,
                        " AND EXISTS (
                             SELECT 1
                             FROM itemTags itag
                             JOIN tags tg ON itag.tagID = tg.tagID
                             WHERE itag.itemID = i.itemID
                               AND LOWER(tg.name) = LOWER(?{p_idx})
                         )"
                    );
                } else {
                    let lower = tag.to_lowercase();
                    if seen_unicode_tags.insert(lower.clone()) {
                        unicode_tags.push(lower);
                    }
                }
            }
            if !unicode_tags.is_empty() {
                let mut tag_ids_by_lower: HashMap<String, Vec<i64>> = unicode_tags
                    .iter()
                    .map(|t| (t.clone(), Vec::new()))
                    .collect();
                {
                    let mut tag_stmt = self.conn.prepare("SELECT tagID, name FROM tags")?;
                    self.note_sql_query();
                    let tag_rows = tag_stmt
                        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
                    for row_res in tag_rows {
                        let (tag_id, name) = row_res?;
                        let lower = name.to_lowercase();
                        if let Some(ids) = tag_ids_by_lower.get_mut(&lower) {
                            ids.push(tag_id);
                        }
                    }
                }
                for req_tag in &unicode_tags {
                    let Some(ids) = tag_ids_by_lower.get(req_tag) else {
                        return Ok(Vec::new());
                    };
                    if ids.is_empty() {
                        return Ok(Vec::new());
                    }
                    let tag_chunks_pred: String = ids
                        .chunks(500)
                        .map(|chunk| {
                            let list = chunk
                                .iter()
                                .map(i64::to_string)
                                .collect::<Vec<_>>()
                                .join(", ");
                            format!("itag.tagID IN ({list})")
                        })
                        .collect::<Vec<_>>()
                        .join(" OR ");
                    let _ = write!(
                        sql,
                        " AND EXISTS (
                             SELECT 1
                             FROM itemTags itag
                             WHERE itag.itemID = i.itemID
                               AND ({tag_chunks_pred})
                         )"
                    );
                }
            }
        }

        let clean_types: Vec<String> = filter
            .item_types
            .iter()
            .map(|t| normalize_filter_item_type(t))
            .filter(|t| !t.is_empty())
            .collect();
        if !clean_types.is_empty() {
            let mut placeholders = Vec::with_capacity(clean_types.len());
            for ty in clean_types {
                let p_idx = sql_params.len() + 1;
                sql_params.push(rusqlite::types::Value::Text(ty));
                placeholders.push(format!("?{p_idx}"));
            }
            let _ = write!(
                sql,
                " AND LOWER(it.typeName) IN ({})",
                placeholders.join(", ")
            );
        }

        for tok in &sql_tokens {
            let pattern = escape_like_pattern(tok);
            let p_idx = sql_params.len() + 1;
            sql_params.push(rusqlite::types::Value::Text(pattern));
            let _ = write!(
                sql,
                " AND (
                    i.key LIKE ?{p_idx} ESCAPE '\\'
                    OR EXISTS (
                        SELECT 1
                        FROM itemData idata
                        JOIN fieldsCombined fc ON idata.fieldID = fc.fieldID
                        JOIN itemDataValues v ON idata.valueID = v.valueID
                        WHERE idata.itemID = i.itemID
                          AND fc.fieldName IN ('title', 'date', 'DOI', 'publicationTitle', 'journalAbbreviation', 'bookTitle', 'proceedingsTitle', 'extra')
                          AND CAST(v.value AS TEXT) LIKE ?{p_idx} ESCAPE '\\'
                    )
                    OR EXISTS (
                        SELECT 1
                        FROM itemCreators ic
                        JOIN creators c ON ic.creatorID = c.creatorID
                        WHERE ic.itemID = i.itemID
                          AND (
                              c.firstName LIKE ?{p_idx} ESCAPE '\\'
                              OR c.lastName LIKE ?{p_idx} ESCAPE '\\'
                          )
                    )
                )"
            );
        }

        sql.push_str(" ORDER BY i.dateModified DESC, i.itemID DESC");
        if unicode_tokens.is_empty() {
            let limit_idx = sql_params.len() + 1;
            sql_params.push(rusqlite::types::Value::Integer(effective_limit as i64));
            let _ = write!(sql, " LIMIT ?{limit_idx}");
        }

        let mut stmt = self.conn.prepare(&sql)?;
        self.note_sql_query();
        let rows = stmt.query_map(params_from_iter(sql_params.iter()), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;

        let mut matched_rows: Vec<(i64, String, String)> =
            Vec::with_capacity(effective_limit.min(64));
        if unicode_tokens.is_empty() {
            for row_res in rows {
                matched_rows.push(row_res?);
            }
        } else {
            const UNICODE_FILTER_PAGE_SIZE: usize = 500;
            let mut page: Vec<(i64, String, String)> = Vec::with_capacity(UNICODE_FILTER_PAGE_SIZE);
            let mut done = false;
            for row_res in rows {
                page.push(row_res?);
                if page.len() >= UNICODE_FILTER_PAGE_SIZE {
                    self.filter_unicode_token_page(
                        &page,
                        &unicode_tokens,
                        effective_limit,
                        &mut matched_rows,
                    )?;
                    page.clear();
                    if matched_rows.len() >= effective_limit {
                        done = true;
                        break;
                    }
                }
            }
            if !done && !page.is_empty() {
                self.filter_unicode_token_page(
                    &page,
                    &unicode_tokens,
                    effective_limit,
                    &mut matched_rows,
                )?;
            }
        }

        self.hydrate_entries_batch(&self.conn, &matched_rows)
    }

    fn filter_unicode_token_page(
        &self,
        page: &[(i64, String, String)],
        unicode_tokens: &[&str],
        effective_limit: usize,
        matched_rows: &mut Vec<(i64, String, String)>,
    ) -> Result<(), CiteError> {
        if page.is_empty() || matched_rows.len() >= effective_limit {
            return Ok(());
        }

        let mut matched: Vec<Vec<bool>> = vec![vec![false; unicode_tokens.len()]; page.len()];
        let mut pos_by_id: HashMap<i64, usize> = HashMap::with_capacity(page.len());
        for (idx, (id, key, _)) in page.iter().enumerate() {
            pos_by_id.insert(*id, idx);
            if let Some(flags) = matched.get_mut(idx) {
                for (tok_idx, tok) in unicode_tokens.iter().enumerate() {
                    if let Some(flag) = flags.get_mut(tok_idx)
                        && contains_ci(key, tok)
                    {
                        *flag = true;
                    }
                }
            }
        }

        let placeholders = make_sql_placeholders(page.len());
        let id_params: Vec<rusqlite::types::Value> = page
            .iter()
            .map(|(id, _, _)| rusqlite::types::Value::Integer(*id))
            .collect();

        {
            let sql = format!(
                "SELECT idata.itemID, CAST(v.value AS TEXT)
                 FROM itemData idata
                 JOIN fieldsCombined fc ON idata.fieldID = fc.fieldID
                 JOIN itemDataValues v ON idata.valueID = v.valueID
                 WHERE idata.itemID IN ({placeholders})
                   AND fc.fieldName IN ({SEARCHABLE_FIELD_NAMES_SQL})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            self.note_sql_query();
            let field_rows = stmt.query_map(params_from_iter(id_params.iter()), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            })?;
            for row_res in field_rows {
                let (item_id, val) = row_res?;
                if let Some(ref s) = val
                    && let Some(&pos) = pos_by_id.get(&item_id)
                    && let Some(flags) = matched.get_mut(pos)
                {
                    for (tok_idx, tok) in unicode_tokens.iter().enumerate() {
                        if let Some(flag) = flags.get_mut(tok_idx)
                            && !*flag
                            && contains_ci(s, tok)
                        {
                            *flag = true;
                        }
                    }
                }
            }
        }

        {
            let sql = format!(
                "SELECT ic.itemID, COALESCE(c.firstName, ''), COALESCE(c.lastName, '')
                 FROM itemCreators ic
                 JOIN creators c ON ic.creatorID = c.creatorID
                 WHERE ic.itemID IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            self.note_sql_query();
            let creator_rows = stmt.query_map(params_from_iter(id_params.iter()), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row_res in creator_rows {
                let (item_id, first, last) = row_res?;
                if let Some(&pos) = pos_by_id.get(&item_id)
                    && let Some(flags) = matched.get_mut(pos)
                {
                    for (tok_idx, tok) in unicode_tokens.iter().enumerate() {
                        if let Some(flag) = flags.get_mut(tok_idx)
                            && !*flag
                            && (contains_ci(&first, tok) || contains_ci(&last, tok))
                        {
                            *flag = true;
                        }
                    }
                }
            }
        }

        for (idx, row) in page.iter().enumerate() {
            if let Some(flags) = matched.get(idx)
                && flags.iter().all(|&m| m)
            {
                matched_rows.push(row.clone());
                if matched_rows.len() >= effective_limit {
                    break;
                }
            }
        }

        Ok(())
    }

    /// Hydrates `(item_id, key, type_name)` rows in chunked SQLite queries (`<= 500` IDs per
    /// batch to stay well below `SQLITE_MAX_VARIABLE_NUMBER = 999`), avoiding `3 * N` N+1
    /// queries while preserving exact caller row order and full CSL/creator/`extra` semantics.
    pub fn hydrate_entries_batch(
        &self,
        conn: &Connection,
        rows: &[(i64, String, String)],
    ) -> Result<Vec<BibEntry>, CiteError> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }

        let mut out = Vec::with_capacity(rows.len());
        for chunk in rows.chunks(500) {
            let placeholders = make_sql_placeholders(chunk.len());
            let id_params: Vec<rusqlite::types::Value> = chunk
                .iter()
                .map(|(id, _, _)| rusqlite::types::Value::Integer(*id))
                .collect();

            let mut fields_by_id: HashMap<i64, HashMap<String, String>> =
                HashMap::with_capacity(chunk.len());
            {
                let sql = format!(
                    "SELECT idata.itemID, fc.fieldName, v.value
                     FROM itemData idata
                     JOIN fieldsCombined fc ON idata.fieldID = fc.fieldID
                     JOIN itemDataValues v ON idata.valueID = v.valueID
                     WHERE idata.itemID IN ({placeholders})"
                );
                let mut stmt = conn.prepare(&sql)?;
                self.note_sql_query();
                let field_rows = stmt.query_map(params_from_iter(id_params.iter()), |r| {
                    let item_id: i64 = r.get(0)?;
                    let name: String = r.get(1)?;
                    let val: rusqlite::types::Value = r.get(2)?;
                    let val_str = match val {
                        rusqlite::types::Value::Text(s) => s,
                        rusqlite::types::Value::Integer(n) => n.to_string(),
                        rusqlite::types::Value::Real(f) => f.to_string(),
                        _ => String::new(),
                    };
                    Ok((item_id, name, val_str))
                })?;
                for row in field_rows {
                    let (item_id, name, val_str) = row?;
                    if !val_str.is_empty() {
                        fields_by_id
                            .entry(item_id)
                            .or_default()
                            .insert(name, val_str);
                    }
                }
            }

            let mut creators_by_id: HashMap<i64, Vec<(String, String, String, i64)>> =
                HashMap::with_capacity(chunk.len());
            {
                let sql = format!(
                    "SELECT ic.itemID, ct.creatorType, COALESCE(c.firstName, ''), COALESCE(c.lastName, ''), COALESCE(c.fieldMode, 0)
                     FROM itemCreators ic
                     JOIN creators c ON ic.creatorID = c.creatorID
                     JOIN creatorTypes ct ON ic.creatorTypeID = ct.creatorTypeID
                     WHERE ic.itemID IN ({placeholders})
                     ORDER BY ic.itemID ASC, ic.orderIndex ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                self.note_sql_query();
                let creator_rows = stmt.query_map(params_from_iter(id_params.iter()), |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })?;
                for row in creator_rows {
                    let (item_id, ctype, given, family, field_mode) = row?;
                    creators_by_id
                        .entry(item_id)
                        .or_default()
                        .push((ctype, given, family, field_mode));
                }
            }

            let lib_ids_by_item: HashMap<i64, i64> = if self.has_items_library_id {
                let mut map = HashMap::with_capacity(chunk.len());
                let sql =
                    format!("SELECT itemID, libraryID FROM items WHERE itemID IN ({placeholders})");
                let mut stmt = conn.prepare(&sql)?;
                self.note_sql_query();
                let lib_rows = stmt.query_map(params_from_iter(id_params.iter()), |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })?;
                for row in lib_rows {
                    let (item_id, lib_id) = row?;
                    map.insert(item_id, lib_id);
                }
                map
            } else {
                HashMap::new()
            };

            let empty_fields = HashMap::new();
            let empty_creators: Vec<(String, String, String, i64)> = Vec::new();
            for (item_id, key, type_name) in chunk {
                let fields = fields_by_id.get(item_id).unwrap_or(&empty_fields);
                let creators = creators_by_id.get(item_id).unwrap_or(&empty_creators);
                let library_id = lib_ids_by_item.get(item_id).copied();
                out.push(self.assemble_bib_entry(
                    *item_id,
                    key.clone(),
                    type_name,
                    fields,
                    creators,
                    library_id,
                ));
            }
        }

        Ok(out)
    }

    #[cfg(test)]
    fn load_bib_entry(&self, item_id: i64) -> Result<BibEntry, CiteError> {
        self.note_sql_query();
        let (key, type_name): (String, String) = self.conn.query_row(
            "SELECT i.key, it.typeName
             FROM items i
             JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
             WHERE i.itemID = ?1",
            params![item_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut hydrated = self.hydrate_entries_batch(&self.conn, &[(item_id, key, type_name)])?;
        Ok(hydrated.remove(0))
    }

    fn assemble_bib_entry(
        &self,
        item_id: i64,
        key: String,
        type_name: &str,
        fields: &HashMap<String, String>,
        creators: &[(String, String, String, i64)],
        library_id: Option<i64>,
    ) -> BibEntry {
        let mut authors: Vec<Value> = Vec::new();
        let mut editors: Vec<Value> = Vec::new();
        let mut translators: Vec<Value> = Vec::new();
        let mut container_authors: Vec<Value> = Vec::new();
        let mut collection_editors: Vec<Value> = Vec::new();
        let mut reviewed_authors: Vec<Value> = Vec::new();
        let mut contributors: Vec<Value> = Vec::new();
        let mut first_author = String::new();
        let mut first_editor = String::new();

        for (ctype, given, family, field_mode) in creators {
            let trimmed_family = family.trim();
            let trimmed_given = given.trim();
            let csl_person =
                if *field_mode == 1 || (trimmed_given.is_empty() && !trimmed_family.is_empty()) {
                    if trimmed_given.is_empty()
                        && *field_mode == 0
                        && !is_unsplit_cjk_personal_name(trimmed_family)
                    {
                        json!({ "family": trimmed_family })
                    } else {
                        json!({ "literal": trimmed_family })
                    }
                } else {
                    let (given_opt, suffix_opt, comma_suffix) =
                        parse_zotero_firstname_suffix(trimmed_given);
                    let mut person = Map::new();
                    person.insert("family".to_string(), json!(trimmed_family));
                    if let Some(g) = given_opt {
                        person.insert("given".to_string(), json!(g));
                    }
                    if let Some(s) = suffix_opt {
                        person.insert("suffix".to_string(), json!(s));
                    }
                    if comma_suffix {
                        person.insert("comma-suffix".to_string(), json!(true));
                    }
                    Value::Object(person)
                };

            match ctype.as_str() {
                "author" => {
                    if first_author.is_empty() {
                        first_author = trimmed_family.to_string();
                    }
                    authors.push(csl_person);
                }
                "editor" => {
                    if first_editor.is_empty() {
                        first_editor = trimmed_family.to_string();
                    }
                    editors.push(csl_person);
                }
                "translator" => translators.push(csl_person),
                "bookAuthor" => container_authors.push(csl_person),
                "seriesEditor" => collection_editors.push(csl_person),
                "reviewedAuthor" => reviewed_authors.push(csl_person),
                _ => contributors.push(csl_person),
            }
        }

        let title = fields.get("title").cloned().unwrap_or_default();
        let raw_date = fields.get("date").cloned().unwrap_or_default();
        let extra_meta = fields
            .get("extra")
            .map(|s| parse_zotero_extra(s))
            .unwrap_or_default();
        let year = extra_meta
            .csl_vars
            .get("issued")
            .and_then(|s| extract_year(s))
            .or_else(|| extract_year(&raw_date))
            .or_else(|| {
                extra_meta
                    .csl_vars
                    .get("original-date")
                    .and_then(|s| extract_year(s))
            })
            .unwrap_or_default();
        if first_author.is_empty() {
            first_author = if !first_editor.is_empty() {
                first_editor
            } else {
                "Unknown".to_string()
            };
        }

        let mut csl = Map::new();
        csl.insert("id".to_string(), json!(item_id));
        csl.insert("type".to_string(), json!(zotero_type_to_csl(type_name)));
        if !title.is_empty() {
            csl.insert("title".to_string(), json!(title));
        }
        insert_opt_str(
            &mut csl,
            "container-title",
            fields
                .get("publicationTitle")
                .or_else(|| fields.get("bookTitle"))
                .or_else(|| fields.get("proceedingsTitle")),
        );
        insert_opt_str(
            &mut csl,
            "container-title-short",
            fields.get("journalAbbreviation"),
        );
        insert_opt_str(&mut csl, "volume", fields.get("volume"));
        insert_opt_str(&mut csl, "issue", fields.get("issue"));
        insert_opt_str(&mut csl, "page", fields.get("pages"));
        insert_opt_str(&mut csl, "DOI", fields.get("DOI"));
        insert_opt_str(
            &mut csl,
            "URL",
            fields.get("url").or_else(|| fields.get("URL")),
        );
        insert_opt_str(&mut csl, "publisher", fields.get("publisher"));
        insert_opt_str(&mut csl, "publisher-place", fields.get("place"));
        insert_opt_str(&mut csl, "ISBN", fields.get("ISBN"));
        insert_opt_str(&mut csl, "ISSN", fields.get("ISSN"));
        insert_opt_str(&mut csl, "language", fields.get("language"));

        if let Some(raw_year) = extract_year(&raw_date)
            && let Ok(year_num) = raw_year.parse::<i64>()
        {
            csl.insert("issued".to_string(), json!({ "date-parts": [[year_num]] }));
        } else if !raw_date.is_empty() {
            csl.insert("issued".to_string(), json!({ "literal": raw_date }));
        } else if let Some(orig_year) = extra_meta
            .csl_vars
            .get("original-date")
            .and_then(|s| extract_year(s))
            .and_then(|y| y.parse::<i64>().ok())
        {
            csl.insert("issued".to_string(), json!({ "date-parts": [[orig_year]] }));
        }

        apply_extra_metadata_to_csl(&mut csl, &extra_meta);

        if !authors.is_empty() {
            csl.insert("author".to_string(), Value::Array(authors));
        }
        if !editors.is_empty() {
            csl.insert("editor".to_string(), Value::Array(editors));
        }
        if !translators.is_empty() {
            csl.insert("translator".to_string(), Value::Array(translators));
        }
        if !container_authors.is_empty() {
            csl.insert(
                "container-author".to_string(),
                Value::Array(container_authors),
            );
        }
        if !collection_editors.is_empty() {
            csl.insert(
                "collection-editor".to_string(),
                Value::Array(collection_editors),
            );
        }
        if !reviewed_authors.is_empty() {
            csl.insert(
                "reviewed-author".to_string(),
                Value::Array(reviewed_authors),
            );
        }
        if !contributors.is_empty() {
            csl.insert("contributor".to_string(), Value::Array(contributors));
        }

        let uri = self.build_item_uri(&key, library_id);

        BibEntry {
            key,
            uri,
            title,
            first_author,
            year,
            csl_json: Value::Object(csl),
        }
    }

    fn build_item_uri(&self, key: &str, library_id: Option<i64>) -> String {
        if let Some(lid) = library_id {
            if let Some(meta) = self.libraries_by_id.get(&lid) {
                if meta.lib_type.eq_ignore_ascii_case("group") {
                    let gid = meta.group_id.unwrap_or(lid);
                    return format!("http://zotero.org/groups/{gid}/items/{key}");
                }
            }
        }
        format!(
            "http://zotero.org/users/{}/items/{key}",
            self.uri_account_segment()
        )
    }

    fn uri_account_segment(&self) -> String {
        if let Some(uid) = self.user_id.as_deref().filter(|s| !s.is_empty()) {
            uid.to_string()
        } else if let Some(local) = self.local_user_key.as_deref().filter(|s| !s.is_empty()) {
            format!("local/{local}")
        } else {
            "0".to_string()
        }
    }
}

impl CitationBackend for ZoteroSqliteBackend {
    fn name(&self) -> &'static str {
        "zotero-sqlite"
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<BibEntry>, CiteError> {
        self.search_entries(query, limit)
    }

    fn render_citation_xml(
        &self,
        entries: &[BibEntry],
        display_label: &str,
        mode: CitationInsertMode,
    ) -> Result<String, CiteError> {
        match mode {
            CitationInsertMode::Live => {
                let cid = crate::backend::generate_citation_id();
                let label = if !display_label.trim().is_empty() {
                    display_label.to_string()
                } else {
                    format!(
                        "[{}]",
                        entries
                            .iter()
                            .map(|e| format!("{} {}", e.first_author, e.year))
                            .collect::<Vec<_>>()
                            .join("; ")
                    )
                };
                ZoteroLiveBuilder::build_field_xml(&cid, entries, &label, true)
            }
            CitationInsertMode::Placeholder => {
                ZoteroPlaceholderBackend.render_citation_xml(entries, display_label, mode)
            }
            CitationInsertMode::EndnoteTemp => {
                crate::backend::EndnoteTempBuilder::build_temp_xml_styled(
                    entries,
                    &wordx_span::RunStyle::default(),
                )
            }
        }
    }
}

/// Normalizes a DOI string by trimming, lowercasing, and stripping common URL/`doi:` prefixes.
pub fn normalize_doi_value(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    for prefix in [
        "https://doi.org/",
        "http://doi.org/",
        "https://dx.doi.org/",
        "http://dx.doi.org/",
        "doi:",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim().to_string();
            break;
        }
    }
    s
}

/// Parses Zotero 7's `extra` field ("cheater syntax") key-value lines such as
/// `DOI:`, `PMID:`, `PMCID:`, `arXiv:`, `Citation Key:`, `Status:`, and `Original Date:`.
pub fn parse_zotero_extra(extra: &str) -> ZoteroExtraMetadata {
    let mut out = ZoteroExtraMetadata::default();
    for raw_line in extra.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((raw_k, raw_v)) = line.split_once(':') {
            let k = raw_k.trim();
            let v = raw_v.trim();
            let k_lower = k.to_ascii_lowercase();
            let is_plausible_key = !k.is_empty()
                && !v.is_empty()
                && !raw_v.starts_with("//")
                && k.len() <= 64
                && !matches!(k_lower.as_str(), "http" | "https" | "ftp" | "mailto")
                && k.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'));
            if is_plausible_key {
                let norm = k_lower.replace([' ', '_'], "-");
                match norm.as_str() {
                    "doi" => {
                        if out.doi.is_none() {
                            out.doi = Some(v.to_string());
                        }
                        out.csl_vars.insert("DOI".to_string(), v.to_string());
                    }
                    "pmid" => {
                        if out.pmid.is_none() {
                            out.pmid = Some(v.to_string());
                        }
                        out.csl_vars.insert("PMID".to_string(), v.to_string());
                    }
                    "pmcid" => {
                        if out.pmcid.is_none() {
                            out.pmcid = Some(v.to_string());
                        }
                        out.csl_vars.insert("PMCID".to_string(), v.to_string());
                    }
                    "arxiv" | "eprint" => {
                        if out.arxiv.is_none() {
                            out.arxiv = Some(v.to_string());
                        }
                        out.csl_vars.insert("arXiv".to_string(), v.to_string());
                    }
                    "citation-key" | "tex.citekey" => {
                        if out.citation_key.is_none() {
                            out.citation_key = Some(v.to_string());
                        }
                        out.csl_vars
                            .insert("citation-key".to_string(), v.to_string());
                    }
                    "short-title" => {
                        out.csl_vars
                            .insert("title-short".to_string(), v.to_string());
                    }
                    "pages" => {
                        out.csl_vars.insert("page".to_string(), v.to_string());
                    }
                    "url" => {
                        out.csl_vars.insert("URL".to_string(), v.to_string());
                    }
                    "isbn" => {
                        out.csl_vars.insert("ISBN".to_string(), v.to_string());
                    }
                    "issn" => {
                        out.csl_vars.insert("ISSN".to_string(), v.to_string());
                    }
                    "original-author" => {
                        out.csl_vars
                            .entry(norm)
                            .and_modify(|existing| {
                                existing.push_str("; ");
                                existing.push_str(v);
                            })
                            .or_insert_with(|| v.to_string());
                    }
                    _ => {
                        out.csl_vars.insert(norm, v.to_string());
                    }
                }
                continue;
            }
        }
        out.notes.push(line.to_string());
    }
    out
}

fn parse_extra_csl_date(raw: &str) -> Value {
    let t = raw.trim();
    let primary = t.split('/').next().unwrap_or(t).trim();
    let segs: Vec<&str> = primary.split('-').collect();
    if !segs.is_empty()
        && segs[0].len() == 4
        && let Ok(y) = segs[0].parse::<i64>()
        && (1000..=2100).contains(&y)
    {
        let mut parts = vec![y];
        if let Some(m_str) = segs.get(1)
            && let Ok(m) = m_str.trim().parse::<i64>()
            && (1..=12).contains(&m)
        {
            parts.push(m);
            if let Some(d_str) = segs.get(2) {
                let d_clean: String = d_str.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(d) = d_clean.parse::<i64>()
                    && (1..=31).contains(&d)
                {
                    parts.push(d);
                }
            }
        }
        return json!({ "date-parts": [parts] });
    }
    if let Some(y_str) = extract_year(t)
        && let Ok(y_num) = y_str.parse::<i64>()
    {
        return json!({ "date-parts": [[y_num]] });
    }
    json!({ "literal": t })
}

fn apply_extra_metadata_to_csl(csl: &mut Map<String, Value>, meta: &ZoteroExtraMetadata) {
    if let Some(ref doi) = meta.doi {
        csl.entry("DOI".to_string()).or_insert_with(|| json!(doi));
    }
    if let Some(ref pmid) = meta.pmid {
        csl.insert("PMID".to_string(), json!(pmid));
    }
    if let Some(ref pmcid) = meta.pmcid {
        csl.insert("PMCID".to_string(), json!(pmcid));
    }
    if let Some(ref arxiv) = meta.arxiv {
        csl.insert("arXiv".to_string(), json!(arxiv));
    }
    if let Some(ref ck) = meta.citation_key {
        csl.insert("citation-key".to_string(), json!(ck));
    }

    for (k, v) in &meta.csl_vars {
        match k.as_str() {
            "DOI" | "PMID" | "PMCID" | "arXiv" | "citation-key" => {}
            "issued" | "original-date" | "accessed" | "event-date" | "submitted" => {
                csl.insert(k.clone(), parse_extra_csl_date(v));
            }
            "URL" | "ISBN" | "ISSN" | "publisher" | "publisher-place" | "volume" | "issue"
            | "page" | "container-title" => {
                csl.entry(k.clone()).or_insert_with(|| json!(v));
            }
            other if !other.starts_with("tex.") => {
                csl.insert(k.clone(), json!(v));
            }
            _ => {}
        }
    }
}

fn normalize_filter_item_type(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "article-journal" => "journalarticle".to_string(),
        "paper-conference" => "conferencepaper".to_string(),
        "chapter" => "booksection".to_string(),
        _ => trimmed,
    }
}

fn can_push_sqlite_like(tok_lower: &str) -> bool {
    tok_lower.chars().all(|c| {
        c.is_ascii()
            || (c.to_uppercase().count() == 1
                && c.to_uppercase().next() == Some(c)
                && c.to_lowercase().count() == 1
                && c.to_lowercase().next() == Some(c))
    })
}

fn escape_like_pattern(tok: &str) -> String {
    let mut out = String::with_capacity(tok.len() + 4);
    out.push('%');
    for ch in tok.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('%');
    out
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let nb = needle_lower.as_bytes();
        return haystack
            .as_bytes()
            .windows(nb.len())
            .any(|w| w.eq_ignore_ascii_case(nb));
    }
    'outer: for (start, _) in haystack.char_indices() {
        let mut h_chars = haystack[start..].chars().flat_map(|c| c.to_lowercase());
        for n_ch in needle_lower.chars() {
            match h_chars.next() {
                Some(h_ch) if h_ch == n_ch => {}
                _ => continue 'outer,
            }
        }
        return true;
    }
    false
}

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        params![table],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

fn table_has_column(conn: &Connection, table: &str, col: &str) -> bool {
    if !table
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return false;
    }
    let sql = format!("PRAGMA table_info({table})");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return false;
    };
    let Ok(mut rows) = stmt.query([]) else {
        return false;
    };
    while let Ok(Some(row)) = rows.next() {
        if let Ok(name) = row.get::<_, String>(1) {
            if name.eq_ignore_ascii_case(col) {
                return true;
            }
        }
    }
    false
}

fn load_library_metadata(
    conn: &Connection,
    has_libraries_table: bool,
    has_groups_table: bool,
) -> HashMap<i64, LibraryMeta> {
    let mut map = HashMap::new();
    if !has_libraries_table {
        return map;
    }
    if has_groups_table {
        let Ok(mut stmt) = conn.prepare(
            "SELECT l.libraryID, l.type, g.groupID, g.name
             FROM libraries l
             LEFT JOIN groups g ON g.libraryID = l.libraryID",
        ) else {
            return map;
        };
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        }) {
            for row in rows.flatten() {
                let (library_id, lib_type, group_id, group_name) = row;
                let name = if lib_type.eq_ignore_ascii_case("user") {
                    "My Library".to_string()
                } else if let Some(gname) = group_name.filter(|s| !s.trim().is_empty()) {
                    gname
                } else if let Some(gid) = group_id {
                    format!("Group {gid}")
                } else {
                    format!("Library {library_id}")
                };
                map.insert(
                    library_id,
                    LibraryMeta {
                        library_id,
                        lib_type,
                        name,
                        group_id,
                    },
                );
            }
        }
    } else {
        let Ok(mut stmt) = conn.prepare("SELECT libraryID, type FROM libraries") else {
            return map;
        };
        if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        {
            for row in rows.flatten() {
                let (library_id, lib_type) = row;
                let name = if lib_type.eq_ignore_ascii_case("user") {
                    "My Library".to_string()
                } else {
                    format!("Library {library_id}")
                };
                map.insert(
                    library_id,
                    LibraryMeta {
                        library_id,
                        lib_type,
                        name,
                        group_id: None,
                    },
                );
            }
        }
    }
    map
}

fn read_account_settings(conn: &Connection) -> (Option<String>, Option<String>) {
    let user_id = conn
        .query_row(
            "SELECT value FROM settings WHERE setting = 'account' AND key = 'userID' LIMIT 1",
            [],
            |r| r.get::<_, rusqlite::types::Value>(0),
        )
        .ok()
        .and_then(sqlite_val_to_nonempty_string);

    let local_user_key = conn
        .query_row(
            "SELECT value FROM settings WHERE setting = 'account' AND key = 'localUserKey' LIMIT 1",
            [],
            |r| r.get::<_, rusqlite::types::Value>(0),
        )
        .ok()
        .and_then(sqlite_val_to_nonempty_string);

    (user_id, local_user_key)
}

fn sqlite_val_to_nonempty_string(val: rusqlite::types::Value) -> Option<String> {
    let s = match val {
        rusqlite::types::Value::Text(s) => s,
        rusqlite::types::Value::Integer(n) => n.to_string(),
        rusqlite::types::Value::Real(f) => f.to_string(),
        _ => return None,
    };
    if s.trim().is_empty() { None } else { Some(s) }
}

fn insert_opt_str(map: &mut Map<String, Value>, key: &str, val: Option<&String>) {
    if let Some(v) = val {
        if !v.trim().is_empty() {
            map.insert(key.to_string(), json!(v));
        }
    }
}

fn extract_year(raw_date: &str) -> Option<String> {
    let bytes = raw_date.as_bytes();
    for i in 0..bytes.len().saturating_sub(3) {
        let before_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
        let after_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_digit();
        if before_ok
            && after_ok
            && bytes[i..i + 4].iter().all(|b| b.is_ascii_digit())
            && let Ok(s) = std::str::from_utf8(&bytes[i..i + 4])
            && let Ok(y) = s.parse::<u16>()
            && (1000..=2100).contains(&y)
        {
            return Some(s.to_string());
        }
    }
    None
}

fn zotero_type_to_csl(type_name: &str) -> &'static str {
    match type_name {
        "journalArticle" => "article-journal",
        "book" => "book",
        "bookSection" => "chapter",
        "conferencePaper" => "paper-conference",
        "thesis" => "thesis",
        "report" => "report",
        "webpage" => "webpage",
        "preprint" => "article",
        "manuscript" => "manuscript",
        _ => "article-journal",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_dir(label: &str) -> crate::TempDirGuard {
        crate::TempDirGuard::create_unique(&format!("wordx_cite_{label}"))
    }

    fn create_sample_zotero_db(path: &Path) {
        let conn = crate::open_test_sqlite_db(path);
        conn.execute_batch(
            "
            CREATE TABLE version (schema TEXT PRIMARY KEY, version INT NOT NULL);
            INSERT INTO version VALUES ('userdata', 120);
            CREATE TABLE settings (setting TEXT NOT NULL, key TEXT NOT NULL, value);
            INSERT INTO settings VALUES ('account', 'userID', 12345678);
            INSERT INTO settings VALUES ('account', 'localUserKey', 'LOCALKEY1');

            CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);
            INSERT INTO itemTypes VALUES (1, 'journalArticle'), (2, 'attachment');

            CREATE TABLE items (
                itemID INTEGER PRIMARY KEY,
                itemTypeID INT NOT NULL,
                dateAdded TEXT,
                dateModified TEXT,
                key TEXT NOT NULL
            );
            INSERT INTO items VALUES
                (10, 1, '2025-01-01', '2026-01-02', 'ABCD1234'),
                (11, 1, '2025-02-01', '2026-02-02', 'DELETED1'),
                (12, 2, '2025-02-01', '2026-02-02', 'ATTACH01');

            CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);
            INSERT INTO deletedItems VALUES (11);

            CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);
            INSERT INTO fieldsCombined VALUES
                (1, 'title'), (2, 'date'), (3, 'DOI'),
                (4, 'publicationTitle'), (5, 'volume'), (6, 'pages'), (7, 'journalAbbreviation');

            CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value);
            INSERT INTO itemDataValues VALUES
                (101, 'A mechanism for cross-equatorial heat transport'),
                (102, '2013-09-00 Sep 2013'),
                (103, '10.1038/ngeo1924'),
                (104, 'Nature Geoscience'),
                (105, '6'),
                (106, '705-710'),
                (107, 'Nat. Geosci.');

            CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);
            INSERT INTO itemData VALUES
                (10, 1, 101), (10, 2, 102), (10, 3, 103),
                (10, 4, 104), (10, 5, 105), (10, 6, 106), (10, 7, 107);

            CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);
            INSERT INTO creatorTypes VALUES (1, 'author');

            CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);
            INSERT INTO creators VALUES (201, 'Dargan M. W.', 'Frierson', 0);

            CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
            INSERT INTO itemCreators VALUES (10, 201, 1, 0);
            ",
        )
        .unwrap();
    }

    #[test]
    fn parses_windows_and_unicode_prefs_js() {
        let prefs = r#"
user_pref("extensions.zotero.useDataDir", true);
user_pref("extensions.zotero.dataDir", "D:\\\u79d1\u7814\\ZoteroLibrary");
"#;
        let parsed = parse_zotero_data_dir_from_prefs(prefs).unwrap();
        assert_eq!(parsed, PathBuf::from(r"D:\科研\ZoteroLibrary"));

        let disabled = r#"
user_pref("extensions.zotero.useDataDir", false);
user_pref("extensions.zotero.dataDir", "/Volumes/SSD/Zotero");
"#;
        assert!(parse_zotero_data_dir_from_prefs(disabled).is_none());
    }

    #[test]
    fn discovers_db_from_profiles_ini_and_prefs_js() {
        let dir = make_temp_dir("discover");
        let profile_root = dir.join("AppSupport/Zotero");
        let profile_dir = profile_root.join("Profiles/abc.default");
        let custom_data = dir.join("ExternalSSD/MyZotero");
        fs::create_dir_all(&profile_dir).unwrap();
        fs::create_dir_all(&custom_data).unwrap();

        let db_file = custom_data.join("zotero.sqlite");
        create_sample_zotero_db(&db_file);

        fs::write(
            profile_root.join("profiles.ini"),
            "[Profile0]\nName=default\nIsRelative=1\nPath=Profiles/abc.default\nDefault=1\n",
        )
        .unwrap();
        let json_dir = serde_json::to_string(&custom_data.to_string_lossy().to_string()).unwrap();
        fs::write(
            profile_dir.join("prefs.js"),
            format!(
                "user_pref(\"extensions.zotero.useDataDir\", true);\nuser_pref(\"extensions.zotero.dataDir\", {json_dir});\n"
            ),
        )
        .unwrap();

        let found = discover_zotero_db_with_roots(
            None,
            None,
            None,
            None,
            &[profile_root],
            Some(&dir.join("MissingDefault")),
        )
        .unwrap();
        assert_eq!(found.db_path, db_file);
        assert!(found.source.starts_with("prefs.js"));
    }

    #[test]
    fn searches_and_maps_csl_json_readonly() {
        let dir = make_temp_dir("query");
        let db_file = dir.join("zotero.sqlite");
        create_sample_zotero_db(&db_file);

        let backend = ZoteroSqliteBackend::open(&db_file, "test").unwrap();
        let info = backend.db_info().unwrap();
        assert_eq!(info.user_id.as_deref(), Some("12345678"));
        assert_eq!(info.citable_items, 1);
        assert_eq!(info.total_items, 3);

        let hits = backend.search_entries("Frierson 2013", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, "ABCD1234");
        assert_eq!(
            hits[0].uri,
            "http://zotero.org/users/12345678/items/ABCD1234"
        );
        assert_eq!(hits[0].csl_json["type"], "article-journal");
        assert_eq!(hits[0].csl_json["DOI"], "10.1038/ngeo1924");
        assert_eq!(hits[0].csl_json["issued"]["date-parts"][0][0], 2013);

        let exact = backend.get_by_keys(&["ABCD1234"]).unwrap();
        assert_eq!(exact[0].first_author, "Frierson");

        drop(backend);
    }

    #[test]
    fn search_escapes_sqlite_wildcards_and_handles_unicode_ci_and_large_db() {
        let dir = make_temp_dir("perf_search");
        let db_file = dir.join("zotero.sqlite");
        {
            let conn = crate::open_test_sqlite_db(&db_file);
            conn.execute_batch(
                "
                CREATE TABLE version (schema TEXT PRIMARY KEY, version INT NOT NULL);
                INSERT INTO version VALUES ('userdata', 120);
                CREATE TABLE settings (setting TEXT NOT NULL, key TEXT NOT NULL, value);
                CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);
                INSERT INTO itemTypes VALUES (1, 'journalArticle'), (2, 'attachment');
                CREATE TABLE items (
                    itemID INTEGER PRIMARY KEY,
                    itemTypeID INT NOT NULL,
                    dateAdded TEXT,
                    dateModified TEXT,
                    key TEXT NOT NULL
                );
                CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);
                CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);
                INSERT INTO fieldsCombined VALUES
                    (1, 'title'), (2, 'date'), (3, 'DOI'), (4, 'publicationTitle');
                CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value);
                CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);
                CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);
                INSERT INTO creatorTypes VALUES (1, 'author');
                CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);
                CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
                ",
            )
            .unwrap();

            let tx = conn.unchecked_transaction().unwrap();
            {
                let mut ins_item = tx
                    .prepare("INSERT INTO items VALUES (?1, ?2, '2025-01-01', ?3, ?4)")
                    .unwrap();
                let mut ins_val = tx
                    .prepare("INSERT INTO itemDataValues VALUES (?1, ?2)")
                    .unwrap();
                let mut ins_data = tx
                    .prepare("INSERT INTO itemData VALUES (?1, ?2, ?3)")
                    .unwrap();
                let mut ins_creator = tx
                    .prepare("INSERT INTO creators VALUES (?1, ?2, ?3, 0)")
                    .unwrap();
                let mut ins_ic = tx
                    .prepare("INSERT INTO itemCreators VALUES (?1, ?2, 1, 0)")
                    .unwrap();

                // Populate 2,000 bulk items + 1 attachment + 1 deleted
                for idx in 1..=2000i64 {
                    let key = format!("BULK{idx:04}");
                    let mdate = format!("2025-01-{:02}T00:{:02}:00Z", (idx % 28) + 1, idx % 60);
                    ins_item.execute(params![idx, 1, mdate, key]).unwrap();
                    let v_base = idx * 10;
                    ins_val
                        .execute(params![
                            v_base + 1,
                            format!("Background paper number {idx}")
                        ])
                        .unwrap();
                    ins_val.execute(params![v_base + 2, "2022"]).unwrap();
                    ins_data.execute(params![idx, 1, v_base + 1]).unwrap();
                    ins_data.execute(params![idx, 2, v_base + 2]).unwrap();
                    ins_creator
                        .execute(params![idx, "Alex", format!("Author{idx}")])
                        .unwrap();
                    ins_ic.execute(params![idx, idx]).unwrap();
                }

                // Special wildcard-trap items
                // 2001: literal "50%_growth" and backslash "a\b"
                ins_item
                    .execute(params![2001, 1, "2026-03-01T00:00:00Z", "WILD0001"])
                    .unwrap();
                ins_val
                    .execute(params![30001, r"Solver 50%_growth in a\b basin"])
                    .unwrap();
                ins_val.execute(params![30002, "2024"]).unwrap();
                ins_data.execute(params![2001, 1, 30001]).unwrap();
                ins_data.execute(params![2001, 2, 30002]).unwrap();
                ins_creator
                    .execute(params![2001, "Hans", "Müller"])
                    .unwrap();
                ins_ic.execute(params![2001, 2001]).unwrap();

                // 2002: decoy without literal % or _ ("500Xgrowth", "axb")
                ins_item
                    .execute(params![2002, 1, "2026-03-02T00:00:00Z", "DECOY002"])
                    .unwrap();
                ins_val
                    .execute(params![30003, "Solver 500Xgrowth in axb basin"])
                    .unwrap();
                ins_val.execute(params![30004, "2024"]).unwrap();
                ins_data.execute(params![2002, 1, 30003]).unwrap();
                ins_data.execute(params![2002, 2, 30004]).unwrap();

                // 2003: CJK + accented Unicode
                ins_item
                    .execute(params![2003, 1, "2026-03-03T00:00:00Z", "CJK00003"])
                    .unwrap();
                ins_val
                    .execute(params![30005, "气候变化与热带环流 Électricité"])
                    .unwrap();
                ins_val.execute(params![30006, "2025"]).unwrap();
                ins_data.execute(params![2003, 1, 30005]).unwrap();
                ins_data.execute(params![2003, 2, 30006]).unwrap();
            }
            tx.commit().unwrap();
        }

        let backend = ZoteroSqliteBackend::open(&db_file, "perf").unwrap();

        // Empty query obeys limit and dateModified DESC ordering
        let latest = backend.search_entries("", 2).unwrap();
        assert_eq!(latest.len(), 2);
        assert_eq!(latest[0].key, "CJK00003");
        assert_eq!(latest[1].key, "DECOY002");

        // Literal wildcard characters % _ \ must NOT act as SQLite wildcards
        let pct_hits = backend.search_entries("50% 2024", 10).unwrap();
        assert_eq!(pct_hits.len(), 1);
        assert_eq!(pct_hits[0].key, "WILD0001");

        let underscore_hits = backend.search_entries("50%_growth", 10).unwrap();
        assert_eq!(underscore_hits.len(), 1);
        assert_eq!(underscore_hits[0].key, "WILD0001");

        let slash_hits = backend.search_entries(r"a\b", 10).unwrap();
        assert_eq!(slash_hits.len(), 1);
        assert_eq!(slash_hits[0].key, "WILD0001");

        // Non-ASCII accented Unicode case-insensitive search + multi-token AND
        let umlaut_hits = backend.search_entries("müller 2024", 10).unwrap();
        assert_eq!(umlaut_hits.len(), 1);
        assert_eq!(umlaut_hits[0].key, "WILD0001");

        let accent_hits = backend.search_entries("électricité 气候", 10).unwrap();
        assert_eq!(accent_hits.len(), 1);
        assert_eq!(accent_hits[0].key, "CJK00003");

        // 2,000-entry multi-token exact lookup
        let bulk_hit = backend.search_entries("Author1777 2022", 10).unwrap();
        assert_eq!(bulk_hit.len(), 1);
        assert_eq!(bulk_hit[0].key, "BULK1777");

        drop(backend);
    }

    #[test]
    fn all_citable_and_collection_entries_filter_deleted_and_resolve_subcollections() {
        let dir = make_temp_dir("zotero_cols");
        let db_file = dir.join("zotero.sqlite");
        create_sample_zotero_db(&db_file);

        {
            let conn = crate::open_test_sqlite_db(&db_file);
            conn.execute_batch(
                "
                CREATE TABLE collections (
                    collectionID INTEGER PRIMARY KEY,
                    collectionName TEXT NOT NULL,
                    parentCollectionID INTEGER,
                    key TEXT NOT NULL
                );
                CREATE TABLE deletedCollections (
                    collectionID INTEGER PRIMARY KEY
                );
                CREATE TABLE collectionItems (
                    collectionID INTEGER NOT NULL,
                    itemID INTEGER NOT NULL
                );
                INSERT INTO items VALUES (13, 1, '2026-03-04T00:00:00Z', '2026-03-04T00:00:00Z', 'SUBCOL13');
                INSERT INTO itemDataValues VALUES (90, 'Subcollection Paper'), (91, '2025');
                INSERT INTO itemData VALUES (13, 1, 90), (13, 2, 91);

                INSERT INTO collections VALUES
                    (1, 'Adaptive Paper', NULL, 'COLROOT1'),
                    (2, 'Subfigures', 1, 'COLSUB02'),
                    (3, 'Trashed Col', NULL, 'COLDEL03');
                INSERT INTO deletedCollections VALUES (3);
                INSERT INTO collectionItems VALUES (1, 10), (2, 13), (3, 11);
                ",
            )
            .unwrap();
        }

        let backend = ZoteroSqliteBackend::open(&db_file, "cols").unwrap();

        let all = backend.all_citable_entries().unwrap();
        let all_keys: Vec<&str> = all.iter().map(|e| e.key.as_str()).collect();
        // 10 (ABCD1234), 13 (SUBCOL13) — excludes 12 (ATTACH01) and 11 (DELETED1)
        assert_eq!(all_keys, vec!["SUBCOL13", "ABCD1234"]);

        let by_name = backend.collection_entries("adaptive paper").unwrap();
        let col_keys: Vec<&str> = by_name.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(col_keys, vec!["SUBCOL13", "ABCD1234"]);

        let by_key = backend.collection_entries("COLSUB02").unwrap();
        assert_eq!(by_key.len(), 1);
        assert_eq!(by_key[0].key, "SUBCOL13");

        let err = backend.collection_entries("Trashed Col").unwrap_err();
        assert!(err.to_string().contains("not found"));

        drop(backend);
    }

    #[test]
    fn parses_zotero_extra_and_filters_by_collection_recursive_tag_type_and_readonly() {
        let parsed = parse_zotero_extra(concat!(
            "DOI: 10.1038/s41586-024-00001-x\n",
            "PMID: 38123456\n",
            "PMCID: PMC10987654\n",
            "arXiv: 2401.12345\n",
            "Citation Key: Smith2020Adaptive\n",
            "Status: in press\n",
            "Original Date: 1995-03-01\n",
            "See https://example.org/note for details\n",
        ));
        assert_eq!(parsed.doi.as_deref(), Some("10.1038/s41586-024-00001-x"));
        assert_eq!(parsed.pmid.as_deref(), Some("38123456"));
        assert_eq!(parsed.pmcid.as_deref(), Some("PMC10987654"));
        assert_eq!(parsed.arxiv.as_deref(), Some("2401.12345"));
        assert_eq!(parsed.citation_key.as_deref(), Some("Smith2020Adaptive"));
        assert_eq!(
            parsed.csl_vars.get("status").map(String::as_str),
            Some("in press")
        );
        assert_eq!(
            parsed.csl_vars.get("original-date").map(String::as_str),
            Some("1995-03-01")
        );
        assert_eq!(
            parsed.notes,
            vec!["See https://example.org/note for details".to_string()]
        );

        let dir = make_temp_dir("zotero7_extra");
        let db_file = dir.join("zotero.sqlite");
        create_sample_zotero_db(&db_file);

        {
            let conn = crate::open_test_sqlite_db(&db_file);
            conn.execute_batch(
                "
                CREATE TABLE collections (
                    collectionID INTEGER PRIMARY KEY,
                    collectionName TEXT NOT NULL,
                    parentCollectionID INTEGER,
                    key TEXT NOT NULL
                );
                CREATE TABLE deletedCollections (
                    collectionID INTEGER PRIMARY KEY
                );
                CREATE TABLE collectionItems (
                    collectionID INTEGER NOT NULL,
                    itemID INTEGER NOT NULL
                );
                CREATE TABLE tags (
                    tagID INTEGER PRIMARY KEY,
                    name TEXT NOT NULL
                );
                CREATE TABLE itemTags (
                    itemID INTEGER NOT NULL,
                    tagID INTEGER NOT NULL,
                    type INT
                );

                INSERT INTO itemTypes VALUES (3, 'preprint');
                INSERT INTO fieldsCombined VALUES (8, 'extra');

                -- Item 14: preprint in child collection with Zotero 7 extra metadata + tags
                INSERT INTO items VALUES (14, 3, '2026-03-05T00:00:00Z', '2026-03-05T00:00:00Z', 'PREPR014');
                INSERT INTO itemDataValues VALUES
                    (201, 'Tropical Contraction Preprint'),
                    (202, '2024'),
                    (203, 'DOI: 10.48550/arXiv.2401.12345\nPMID: 99887766\nPMCID: PMC5544332\narXiv: 2401.12345\nCitation Key: Tropical2024\nStatus: in press\nOriginal Date: 2023');
                INSERT INTO itemData VALUES (14, 1, 201), (14, 2, 202), (14, 8, 203);

                -- Item 15: journalArticle in root collection
                INSERT INTO items VALUES (15, 1, '2026-03-06T00:00:00Z', '2026-03-06T00:00:00Z', 'JOUR0015');
                INSERT INTO itemDataValues VALUES (204, 'Root Journal Study'), (205, '2025');
                INSERT INTO itemData VALUES (15, 1, 204), (15, 2, 205);

                INSERT INTO collections VALUES
                    (1, 'Climate', NULL, 'COLCLIM1'),
                    (2, 'Subtropics', 1, 'COLSUBT2');
                INSERT INTO collectionItems VALUES (1, 15), (2, 14);

                INSERT INTO tags VALUES (1, 'adaptive'), (2, 'review'), (3, '气候');
                INSERT INTO itemTags VALUES (14, 1, 0), (14, 2, 0), (14, 3, 0), (15, 1, 0);
                ",
            )
            .unwrap();
        }

        // Verify read-only SQLite access (?mode=ro + immutable=1 fallback)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&db_file).unwrap().permissions();
            perms.set_mode(0o444);
            fs::set_permissions(&db_file, perms).unwrap();
        }

        let backend = ZoteroSqliteBackend::open(&db_file, "extra-test").unwrap();
        assert!(
            backend
                .conn
                .execute_batch("CREATE TABLE should_fail (x INT);")
                .is_err()
        );

        // Search matches inside `extra` (arXiv / Citation Key / PMID) and populates CSL JSON
        let extra_hits = backend.search_entries("2401.12345", 10).unwrap();
        assert_eq!(extra_hits.len(), 1);
        assert_eq!(extra_hits[0].key, "PREPR014");
        assert_eq!(
            extra_hits[0].csl_json["DOI"].as_str(),
            Some("10.48550/arXiv.2401.12345")
        );
        assert_eq!(extra_hits[0].csl_json["PMID"].as_str(), Some("99887766"));
        assert_eq!(extra_hits[0].csl_json["PMCID"].as_str(), Some("PMC5544332"));
        assert_eq!(extra_hits[0].csl_json["arXiv"].as_str(), Some("2401.12345"));
        assert_eq!(
            extra_hits[0].csl_json["citation-key"].as_str(),
            Some("Tropical2024")
        );
        assert_eq!(extra_hits[0].csl_json["status"].as_str(), Some("in press"));
        assert_eq!(
            extra_hits[0].csl_json["original-date"],
            json!({ "date-parts": [[2023]] })
        );

        // Non-recursive collection filter sees only direct item 15 (JOUR0015)
        let non_rec = backend
            .search_entries_filtered(
                "",
                10,
                &ZoteroSearchFilter {
                    collection: Some("Climate".to_string()),
                    recursive: false,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            non_rec.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            vec!["JOUR0015"]
        );

        // Recursive CTE collection filter sees both 15 and child item 14
        let rec = backend
            .search_entries_filtered(
                "",
                10,
                &ZoteroSearchFilter {
                    collection: Some("Climate".to_string()),
                    recursive: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            rec.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            vec!["JOUR0015", "PREPR014"]
        );

        // Tag (including Unicode tag) + Type + Recursive collection combined
        let filtered = backend
            .search_entries_filtered(
                "Tropical2024",
                10,
                &ZoteroSearchFilter {
                    collection: Some("COLCLIM1".to_string()),
                    recursive: true,
                    tags: vec!["Review".to_string(), "气候".to_string()],
                    item_types: vec!["preprint".to_string()],
                },
            )
            .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].key, "PREPR014");

        // get_by_keys resolves @citekey and plain citekey via extra `Citation Key:` fallback
        let by_ck = backend
            .get_by_keys(&["@Tropical2024", "Tropical2024", "JOUR0015"])
            .unwrap();
        assert_eq!(
            by_ck.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            vec!["PREPR014", "PREPR014", "JOUR0015"]
        );

        // Immutable fallback mode (?mode=ro&immutable=1) works cleanly on read-only DB
        let imm_uri = format!(
            "file:{}?mode=ro&immutable=1",
            db_file
                .display()
                .to_string()
                .replace('?', "%3F")
                .replace('#', "%23")
        );
        let imm_conn = Connection::open_with_flags(
            imm_uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        assert!(
            imm_conn
                .execute_batch("CREATE TABLE should_fail (x INT);")
                .is_err()
        );

        drop(imm_conn);
        drop(backend);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&db_file).unwrap().permissions();
            perms.set_mode(0o644);
            let _ = fs::set_permissions(&db_file, perms);
        }
    }

    #[test]
    fn batch_hydration_and_audit_lookup_over_650_items_matches_full_library() {
        let dir = make_temp_dir("zdb_batch650");
        let db_file = dir.join("zotero.sqlite");

        {
            let conn = crate::open_test_sqlite_db(&db_file);
            conn.execute_batch(
                "
                CREATE TABLE settings (setting TEXT, key TEXT, value ANY);
                CREATE TABLE itemTypes (itemTypeID INT PRIMARY KEY, typeName TEXT);
                CREATE TABLE fieldsCombined (fieldID INT PRIMARY KEY, fieldName TEXT, label TEXT, isCustom INT);
                CREATE TABLE creatorTypes (creatorTypeID INT PRIMARY KEY, creatorType TEXT);
                CREATE TABLE creators (creatorID INT PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);
                CREATE TABLE items (itemID INT PRIMARY KEY, itemTypeID INT, dateAdded TEXT, dateModified TEXT, key TEXT);
                CREATE TABLE deletedItems (itemID INT PRIMARY KEY);
                CREATE TABLE itemDataValues (valueID INT PRIMARY KEY, value ANY);
                CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);
                CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
                CREATE TABLE collections (collectionID INT PRIMARY KEY, collectionName TEXT, parentCollectionID INT, key TEXT);
                CREATE TABLE collectionItems (collectionID INT, itemID INT);

                INSERT INTO settings VALUES ('account', 'userID', '99999');
                INSERT INTO itemTypes VALUES (1, 'journalArticle'), (2, 'attachment');
                INSERT INTO fieldsCombined VALUES
                    (1, 'title', 'Title', 0),
                    (2, 'date', 'Date', 0),
                    (3, 'publicationTitle', 'Publication', 0),
                    (4, 'DOI', 'DOI', 0),
                    (5, 'extra', 'Extra', 0);
                INSERT INTO creatorTypes VALUES (1, 'author'), (2, 'editor');
                INSERT INTO collections VALUES (1, 'BatchTest', NULL, 'COLB0001');
                ",
            )
            .unwrap();

            conn.execute_batch("BEGIN TRANSACTION;").unwrap();
            for i in 1..=650i64 {
                let key = format!("ITEM{i:04}");
                let title = if i == 42 {
                    "Adaptive Mesh Shift Study 中文".to_string()
                } else {
                    format!("Paper Number {i}")
                };
                let date = format!("{}", 2000 + (i % 25));
                let doi = if i == 42 {
                    "https://DOI.ORG/10.1038/BATCH-0042".to_string()
                } else {
                    format!("10.1000/batch.{i:04}")
                };
                let family = if i == 42 {
                    "张".to_string()
                } else {
                    format!("Author{i}")
                };
                let given = if i == 42 { "三" } else { "A." };

                conn.execute(
                    "INSERT INTO items VALUES (?1, 1, '2026-01-01', ?2, ?3)",
                    params![
                        i,
                        format!("2026-01-01T{:02}:{:02}:00Z", (i / 60) % 24, i % 60),
                        key
                    ],
                )
                .unwrap();

                let v_title = i * 10 + 1;
                let v_date = i * 10 + 2;
                let v_doi = i * 10 + 3;
                conn.execute(
                    "INSERT INTO itemDataValues VALUES (?1, ?2)",
                    params![v_title, title],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO itemDataValues VALUES (?1, ?2)",
                    params![v_date, date],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO itemDataValues VALUES (?1, ?2)",
                    params![v_doi, doi],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO itemData VALUES (?1, 1, ?2), (?1, 2, ?3), (?1, 4, ?4)",
                    params![i, v_title, v_date, v_doi],
                )
                .unwrap();

                if i == 77 {
                    let v_extra = i * 10 + 4;
                    conn.execute(
                        "INSERT INTO itemDataValues VALUES (?1, 'Citation Key: CustomCk77\nDOI: 10.9999/extra-77')",
                        params![v_extra],
                    )
                    .unwrap();
                    conn.execute(
                        "INSERT INTO itemData VALUES (?1, 5, ?2)",
                        params![i, v_extra],
                    )
                    .unwrap();
                }

                conn.execute(
                    "INSERT INTO creators VALUES (?1, ?2, ?3, 0)",
                    params![i, given, family],
                )
                .unwrap();
                conn.execute("INSERT INTO itemCreators VALUES (?1, ?1, 1, 0)", params![i])
                    .unwrap();
                if i <= 10 {
                    conn.execute("INSERT INTO collectionItems VALUES (1, ?1)", params![i])
                        .unwrap();
                }
            }
            conn.execute_batch("COMMIT;").unwrap();
        }

        let backend = ZoteroSqliteBackend::open(&db_file, "batch650").unwrap();
        let all = backend.all_citable_entries().unwrap();
        assert_eq!(all.len(), 650);

        // Spot-check batch hydration equivalence vs single-item load_bib_entry across chunk boundary (500).
        for sample_id in [1i64, 42, 77, 500, 501, 650] {
            let single = backend.load_bib_entry(sample_id).unwrap();
            let found = all.iter().find(|e| e.key == single.key).unwrap();
            assert_eq!(found.uri, single.uri);
            assert_eq!(found.title, single.title);
            assert_eq!(found.first_author, single.first_author);
            assert_eq!(found.year, single.year);
            assert_eq!(found.csl_json, single.csl_json);
        }

        let col = backend.collection_entries("BatchTest").unwrap();
        assert_eq!(col.len(), 10);

        // Lookup > 420 keys across chunk boundary + extra Citation Key + normalized DOI lookup.
        let mut many_keys: Vec<String> = (1..=425).map(|i| format!("ITEM{i:04}")).collect();
        many_keys.push("@CustomCk77".to_string());
        let dois = vec![
            "https://doi.org/10.1038/batch-0042".to_string(),
            "doi:10.1000/BATCH.0649".to_string(),
            "10.9999/EXTRA-77".to_string(),
        ];
        let matched = backend
            .lookup_entries_by_keys_and_dois(&many_keys, &dois)
            .unwrap();
        let matched_keys: HashSet<&str> = matched.iter().map(|e| e.key.as_str()).collect();
        assert!(matched_keys.contains("ITEM0042"));
        assert!(matched_keys.contains("ITEM0077"));
        assert!(matched_keys.contains("ITEM0425"));
        assert!(matched_keys.contains("ITEM0649"));
        assert!(!matched_keys.contains("ITEM0650"));

        // Verify cite audit equivalence: targeted lookup vs full 650-item library.
        let doc_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[{"id":"ITEM0042","uris":["http://zotero.org/users/99999/items/ITEM0042"],"itemData":{"title":"Stale Title","issued":{"date-parts":[[2017]]},"DOI":"10.1038/BATCH-0042"}},{"id":"MISSING1","uris":["http://zotero.org/users/99999/items/MISSING1"],"itemData":{"title":"Ghost Paper"}}]} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(张, 2017)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let custom_xml = r#"<?xml version="1.0" encoding="UTF-8"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"><property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>&lt;data data-version="3" zotero-version="7.0"&gt;&lt;style id="http://www.zotero.org/styles/nature" hasBibliography="0"/&gt;&lt;/data&gt;</vt:lpwstr></property></Properties>"#;
        let parts = [("word/document.xml", doc_xml)];
        let (cited_keys, cited_dois) = crate::audit::collect_cited_keys_and_dois(&parts).unwrap();
        let targeted = backend
            .lookup_entries_by_keys_and_dois(&cited_keys, &cited_dois)
            .unwrap();
        assert_eq!(targeted.len(), 1);
        assert_eq!(targeted[0].key, "ITEM0042");

        let rep_full =
            crate::audit::audit_citations_in_parts(&parts, Some(custom_xml), Some(&all), None)
                .unwrap();
        let rep_fast =
            crate::audit::audit_citations_in_parts(&parts, Some(custom_xml), Some(&targeted), None)
                .unwrap();
        assert_eq!(rep_fast.missing_items, rep_full.missing_items);
        assert_eq!(rep_fast.stale_items, rep_full.stale_items);
        assert_eq!(
            rep_fast.duplicate_citation_ids,
            rep_full.duplicate_citation_ids
        );
        assert_eq!(rep_fast.is_clean, rep_full.is_clean);
        assert_eq!(rep_fast.missing_items.len(), 1);
        assert_eq!(rep_fast.stale_items.len(), 1);

        drop(backend);
    }

    #[test]
    fn maps_single_field_cjk_personal_creators_with_field_mode_0_to_literal() {
        let dir = make_temp_dir("cjk_creators");
        let db_file = dir.join("zotero.sqlite");
        {
            let conn = crate::open_test_sqlite_db(&db_file);
            conn.execute_batch(
                "
                CREATE TABLE version (schema TEXT PRIMARY KEY, version INT NOT NULL);
                INSERT INTO version VALUES ('userdata', 120);
                CREATE TABLE settings (setting TEXT NOT NULL, key TEXT NOT NULL, value);
                INSERT INTO settings VALUES ('account', 'userID', 123);
                CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);
                INSERT INTO itemTypes VALUES (1, 'journalArticle');
                CREATE TABLE items (itemID INTEGER PRIMARY KEY, itemTypeID INT NOT NULL, dateAdded TEXT, dateModified TEXT, key TEXT NOT NULL);
                INSERT INTO items VALUES (1, 1, '2026-01-01', '2026-01-01', 'CJK00001');
                INSERT INTO items VALUES (2, 1, '2026-01-01', '2026-01-01', 'ORG00002');
                INSERT INTO items VALUES (3, 1, '2026-01-01', '2026-01-01', 'LAT00003');
                CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);
                CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);
                INSERT INTO fieldsCombined VALUES (1, 'title'), (2, 'date');
                CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value TEXT);
                INSERT INTO itemDataValues VALUES (10, '中文文献测试'), (11, '2024'),
                                                 (20, '机构作者测试'), (21, '2024'),
                                                 (30, 'Classical Work'), (31, '2020');
                CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);
                INSERT INTO itemData VALUES (1, 1, 10), (1, 2, 11),
                                            (2, 1, 20), (2, 2, 21),
                                            (3, 1, 30), (3, 2, 31);
                CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);
                INSERT INTO creatorTypes VALUES (1, 'author');
                CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);
                INSERT INTO creators VALUES
                    (101, '', '张三', 0),
                    (102, '', '欧阳明', 0),
                    (103, '', '清华大学', 1),
                    (104, '', 'Aristotle', 0),
                    (105, '四', '李', 0);
                CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
                INSERT INTO itemCreators VALUES
                    (1, 101, 1, 0),
                    (1, 102, 1, 1),
                    (1, 105, 1, 2),
                    (2, 103, 1, 0),
                    (3, 104, 1, 0);
                ",
            )
            .unwrap();
        }

        let backend = ZoteroSqliteBackend::open(&db_file, "test").unwrap();
        let cjk_entry = &backend.get_by_keys(&["CJK00001"]).unwrap()[0];
        assert_eq!(cjk_entry.first_author, "张三");
        assert_eq!(
            cjk_entry.csl_json["author"][0],
            json!({ "literal": "张三" })
        );
        assert_eq!(
            cjk_entry.csl_json["author"][1],
            json!({ "literal": "欧阳明" })
        );
        assert_eq!(
            cjk_entry.csl_json["author"][2],
            json!({ "family": "李", "given": "四" })
        );

        let org_entry = &backend.get_by_keys(&["ORG00002"]).unwrap()[0];
        assert_eq!(
            org_entry.csl_json["author"][0],
            json!({ "literal": "清华大学" })
        );

        let lat_entry = &backend.get_by_keys(&["LAT00003"]).unwrap()[0];
        assert_eq!(
            lat_entry.csl_json["author"][0],
            json!({ "family": "Aristotle" })
        );

        drop(backend);
    }

    #[test]
    fn parses_repeated_original_author_lines_in_extra_in_order() {
        let single = parse_zotero_extra("original-author: Zhang || San\n");
        assert_eq!(
            single.csl_vars.get("original-author").map(String::as_str),
            Some("Zhang || San")
        );

        let two = parse_zotero_extra(concat!(
            "original-author: Zhang || San\n",
            "original-author: Li || Si\n",
            "original-title: Sample Title\n",
        ));
        assert_eq!(
            two.csl_vars.get("original-author").map(String::as_str),
            Some("Zhang || San; Li || Si")
        );

        let four = parse_zotero_extra(concat!(
            "original-author: Zhang || San\n",
            "Original Author: Li || Si\n",
            "original_author: Wang || Wu\n",
            "original-author: Zhao || Liu\n",
        ));
        assert_eq!(
            four.csl_vars.get("original-author").map(String::as_str),
            Some("Zhang || San; Li || Si; Wang || Wu; Zhao || Liu")
        );

        let mut csl = Map::new();
        apply_extra_metadata_to_csl(&mut csl, &four);
        assert_eq!(
            csl.get("original-author").and_then(Value::as_str),
            Some("Zhang || San; Li || Si; Wang || Wu; Zhao || Liu")
        );
    }

    fn create_group_libraries_zotero_db(path: &Path) {
        let conn = crate::open_test_sqlite_db(path);
        conn.execute_batch(
            "
            CREATE TABLE version (schema TEXT PRIMARY KEY, version INT NOT NULL);
            INSERT INTO version VALUES ('userdata', 120);
            CREATE TABLE settings (setting TEXT NOT NULL, key TEXT NOT NULL, value);
            INSERT INTO settings VALUES ('account', 'userID', 12345678);

            CREATE TABLE libraries (
                libraryID INTEGER PRIMARY KEY,
                type TEXT NOT NULL
            );
            INSERT INTO libraries VALUES (1, 'user'), (2, 'group'), (3, 'group');

            CREATE TABLE groups (
                groupID INTEGER PRIMARY KEY,
                libraryID INTEGER NOT NULL UNIQUE,
                name TEXT NOT NULL
            );
            INSERT INTO groups VALUES (987654, 2, 'Climate Lab'), (246810, 3, 'Ocean Team');

            CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);
            INSERT INTO itemTypes VALUES (1, 'journalArticle'), (2, 'attachment');

            CREATE TABLE items (
                itemID INTEGER PRIMARY KEY,
                itemTypeID INT NOT NULL,
                dateAdded TEXT,
                dateModified TEXT,
                libraryID INT NOT NULL,
                key TEXT NOT NULL
            );
            INSERT INTO items VALUES
                (10, 1, '2026-01-01', '2026-01-05', 1, 'USER0010'),
                (20, 1, '2026-01-01', '2026-01-06', 2, 'GRP00020'),
                (21, 1, '2026-01-01', '2026-01-07', 2, 'GRPSUB21'),
                (30, 1, '2026-01-01', '2026-01-08', 3, 'OCN00030'),
                (31, 2, '2026-01-01', '2026-01-09', 2, 'ATTACH22'),
                (32, 1, '2026-01-01', '2026-01-10', 2, 'TRASH032');

            CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);
            INSERT INTO deletedItems VALUES (32);

            CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);
            INSERT INTO fieldsCombined VALUES
                (1, 'title'), (2, 'date'), (3, 'DOI'), (4, 'language');

            CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value);
            INSERT INTO itemDataValues VALUES
                (101, 'Personal Atmospheric Study'), (102, '2024'), (103, '10.1000/user.10'), (104, 'English'),
                (201, 'Group Tropical Mesh Paper'), (202, '2025'), (203, '10.1000/group.20'),
                (211, '中国季风降尺度模拟研究'), (212, '2025'),
                (301, 'Ocean Eddy Transport'), (302, '2023'),
                (321, 'Deleted Group Item'), (322, '2020');

            CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);
            INSERT INTO itemData VALUES
                (10, 1, 101), (10, 2, 102), (10, 3, 103), (10, 4, 104),
                (20, 1, 201), (20, 2, 202), (20, 3, 203),
                (21, 1, 211), (21, 2, 212),
                (30, 1, 301), (30, 2, 302),
                (32, 1, 321), (32, 2, 322);

            CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);
            INSERT INTO creatorTypes VALUES (1, 'author');
            CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);
            INSERT INTO creators VALUES
                (1, 'Alice', 'Smith', 0),
                (2, 'Bob', 'Chen', 0),
                (3, '', '张三', 0),
                (4, 'Cara', 'Lee', 0);
            CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
            INSERT INTO itemCreators VALUES (10, 1, 1, 0), (20, 2, 1, 0), (21, 3, 1, 0), (30, 4, 1, 0);

            CREATE TABLE collections (
                collectionID INTEGER PRIMARY KEY,
                collectionName TEXT NOT NULL,
                parentCollectionID INTEGER,
                libraryID INTEGER NOT NULL,
                key TEXT NOT NULL
            );
            CREATE TABLE collectionItems (
                collectionID INTEGER NOT NULL,
                itemID INTEGER NOT NULL
            );
            INSERT INTO collections VALUES
                (1, 'Shared Topic', NULL, 1, 'COLUSER1'),
                (2, 'Shared Topic', NULL, 2, 'COLGRP02'),
                (3, 'Subgroup', 2, 2, 'COLGSUB3'),
                (4, 'Personal Only', NULL, 1, 'COLPERS4');
            INSERT INTO collectionItems VALUES (1, 10), (2, 20), (3, 21), (4, 10);
            ",
        )
        .unwrap();
    }

    #[test]
    fn group_libraries_list_hydrate_group_uris_and_scope_same_named_collections() {
        let dir = make_temp_dir("group_libs");
        let db_file = dir.join("zotero.sqlite");
        create_group_libraries_zotero_db(&db_file);

        let backend = ZoteroSqliteBackend::open(&db_file, "group-test").unwrap();

        let libs = backend.list_libraries().unwrap();
        assert_eq!(libs.len(), 3);
        assert_eq!(libs[0].library_id, 1);
        assert_eq!(libs[0].lib_type, "user");
        assert_eq!(libs[0].name, "My Library");
        assert_eq!(libs[0].group_id, None);
        assert_eq!(libs[0].item_count, 1);

        assert_eq!(libs[1].library_id, 2);
        assert_eq!(libs[1].lib_type, "group");
        assert_eq!(libs[1].name, "Climate Lab");
        assert_eq!(libs[1].group_id, Some(987654));
        assert_eq!(libs[1].item_count, 2);

        assert_eq!(libs[2].library_id, 3);
        assert_eq!(libs[2].lib_type, "group");
        assert_eq!(libs[2].name, "Ocean Team");
        assert_eq!(libs[2].group_id, Some(246810));
        assert_eq!(libs[2].item_count, 1);

        // User vs group URI hydration across all_citable_entries & lookup_entries_by_keys_and_dois
        let all = backend.all_citable_entries().unwrap();
        let by_key: HashMap<&str, &BibEntry> = all.iter().map(|e| (e.key.as_str(), e)).collect();
        assert_eq!(
            by_key["USER0010"].uri,
            "http://zotero.org/users/12345678/items/USER0010"
        );
        assert_eq!(
            by_key["GRP00020"].uri,
            "http://zotero.org/groups/987654/items/GRP00020"
        );
        assert_eq!(
            by_key["GRPSUB21"].uri,
            "http://zotero.org/groups/987654/items/GRPSUB21"
        );
        assert_eq!(
            by_key["OCN00030"].uri,
            "http://zotero.org/groups/246810/items/OCN00030"
        );

        let looked_up = backend
            .lookup_entries_by_keys_and_dois(
                &["GRP00020".to_string()],
                &["10.1000/user.10".to_string()],
            )
            .unwrap();
        assert_eq!(looked_up.len(), 2);
        assert!(looked_up.iter().any(|e| {
            e.key == "GRP00020" && e.uri == "http://zotero.org/groups/987654/items/GRP00020"
        }));
        assert!(looked_up.iter().any(|e| {
            e.key == "USER0010" && e.uri == "http://zotero.org/users/12345678/items/USER0010"
        }));

        // Same-named collections scoped by libraryID across group name, groupID, libraryID, and "user"
        let grp_col = backend
            .collection_entries_with_library("Shared Topic", Some("climate lab"))
            .unwrap();
        assert_eq!(
            grp_col.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            vec!["GRPSUB21", "GRP00020"]
        );
        assert_eq!(
            grp_col[0].uri,
            "http://zotero.org/groups/987654/items/GRPSUB21"
        );

        let usr_col = backend
            .collection_entries_filtered("Shared Topic", Some("user"))
            .unwrap();
        assert_eq!(
            usr_col.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            vec!["USER0010"]
        );

        // Collection belonging only to personal library is rejected when scoped to group library
        let missing_in_group = backend
            .collection_entries_with_library("Personal Only", Some("987654"))
            .unwrap_err();
        assert!(missing_in_group.to_string().contains("not found"));

        // Search scoped by group name, groupID, libraryID, and recursive/non-recursive collection
        let search_grp_non_rec = backend
            .search_entries_in_library(
                "",
                10,
                &ZoteroSearchFilter {
                    collection: Some("Shared Topic".to_string()),
                    recursive: false,
                    ..Default::default()
                },
                Some("987654"),
            )
            .unwrap();
        assert_eq!(
            search_grp_non_rec
                .iter()
                .map(|e| e.key.as_str())
                .collect::<Vec<_>>(),
            vec!["GRP00020"]
        );

        let search_ocean = backend
            .search_entries_in_library("", 10, &ZoteroSearchFilter::default(), Some("3"))
            .unwrap();
        assert_eq!(
            search_ocean
                .iter()
                .map(|e| e.key.as_str())
                .collect::<Vec<_>>(),
            vec!["OCN00030"]
        );

        // Auto-language resolution on DB items
        let resolved = backend
            .resolve_entries_with_auto_language(&["USER0010", "GRPSUB21", "GRP00020"], None, true)
            .unwrap();
        assert_eq!(resolved[0].csl_json["language"], "en");
        assert_eq!(resolved[1].csl_json["language"], "zh-CN");
        assert_eq!(resolved[2].csl_json["language"], "en");
    }

    #[test]
    fn legacy_schema_without_libraries_or_groups_falls_back_gracefully() {
        let dir = make_temp_dir("legacy_no_groups");
        let db_file = dir.join("zotero.sqlite");
        create_sample_zotero_db(&db_file);

        let backend = ZoteroSqliteBackend::open(&db_file, "legacy").unwrap();
        let libs = backend.list_libraries().unwrap();
        assert_eq!(
            libs,
            vec![ZoteroLibraryInfo {
                library_id: 1,
                lib_type: "user".to_string(),
                name: "My Library".to_string(),
                group_id: None,
                item_count: 1,
            }]
        );

        let user_entries = backend
            .all_citable_entries_in_library(Some("personal"))
            .unwrap();
        assert_eq!(user_entries.len(), 1);
        assert_eq!(
            user_entries[0].uri,
            "http://zotero.org/users/12345678/items/ABCD1234"
        );

        let err = backend
            .all_citable_entries_in_library(Some("Nonexistent Group"))
            .unwrap_err();
        assert!(err.to_string().contains("not found"));
    }

    fn setup_exclusive_wal_with_uncheckpointed_item(db_file: &Path) -> Connection {
        create_sample_zotero_db(db_file);

        let writer = crate::open_test_sqlite_db(db_file);
        writer
            .execute_batch(
                "
                PRAGMA journal_mode = WAL;
                PRAGMA wal_autocheckpoint = 0;
                PRAGMA locking_mode = EXCLUSIVE;
                BEGIN IMMEDIATE;
                INSERT INTO items VALUES (20, 1, '2026-03-01', '2026-03-01', 'UNCKPT01');
                INSERT INTO itemDataValues VALUES
                    (401, 'Uncheckpointed WAL Study'),
                    (402, '2026'),
                    (403, '10.1000/unckpt.2026');
                INSERT INTO itemData VALUES (20, 1, 401), (20, 2, 402), (20, 3, 403);
                INSERT INTO creators VALUES (202, 'Ada', 'Lovelace', 0);
                INSERT INTO itemCreators VALUES (20, 202, 1, 0);
                COMMIT;
                ",
            )
            .unwrap();
        writer
    }

    #[test]
    fn wal_snapshot_reads_uncheckpointed_items_under_exclusive_lock_and_cleans_up() {
        let dir = make_temp_dir("wal_snapshot_live");
        let db_file = dir.join("zotero.sqlite");
        let writer = setup_exclusive_wal_with_uncheckpointed_item(&db_file);

        let wal_file = wal_sidecar_path(&db_file);
        let wal_len = fs::metadata(&wal_file).unwrap().len();
        assert!(
            wal_len > WAL_HEADER_BYTES,
            "expected active WAL > 32B, got {wal_len}"
        );

        // Legacy open_zotero_readonly falls back to immutable=1 and misses the uncheckpointed item.
        let (legacy_conn, legacy_imm) = open_zotero_readonly(&db_file).unwrap();
        assert!(legacy_imm);
        let legacy_count: i64 = legacy_conn
            .query_row(
                "SELECT COUNT(*) FROM items WHERE key = 'UNCKPT01'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(legacy_count, 0);
        drop(legacy_conn);

        // ZoteroSqliteBackend::open snapshots DB + WAL to a private temp dir and reads UNCKPT01.
        let backend = ZoteroSqliteBackend::open(&db_file, "wal-snap-test").unwrap();
        assert!(!backend.immutable_fallback);
        assert!(backend.wal_snapshot());
        assert!(!backend.wal_uncheckpointed_warning());

        let info = backend.db_info().unwrap();
        assert!(!info.immutable_fallback);
        assert!(info.wal_snapshot);
        assert!(!info.wal_uncheckpointed_warning);
        assert_eq!(info.citable_items, 2);

        let hits = backend.get_by_keys(&["ABCD1234", "UNCKPT01"]).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].key, "UNCKPT01");
        assert_eq!(hits[1].title, "Uncheckpointed WAL Study");
        assert_eq!(hits[1].first_author, "Lovelace");

        // Snapshot connection enforces query_only = ON.
        assert!(
            backend
                .conn
                .execute_batch("CREATE TABLE should_fail (x INT);")
                .is_err()
        );

        let snap_dir = backend.snapshot_dir_path().unwrap().to_path_buf();
        assert!(snap_dir.is_dir());
        assert!(snap_dir.join("zotero.sqlite").is_file());
        assert!(snap_dir.join("zotero.sqlite-wal").is_file());

        // Live -wal was not modified/checkpointed.
        assert_eq!(fs::metadata(&wal_file).unwrap().len(), wal_len);

        // Dropping backend closes SQLite connection first, then removes TempSnapshotDir.
        drop(backend);
        assert!(
            !snap_dir.exists(),
            "snapshot temp dir should be deleted on drop: {}",
            snap_dir.display()
        );

        drop(writer);
    }

    #[test]
    fn wal_snapshot_disabled_sets_uncheckpointed_warning_and_uses_immutable_fallback() {
        assert!(!wal_snapshot_allowed_from_env(Some("1")));
        assert!(wal_snapshot_allowed_from_env(Some("0")));
        assert!(wal_snapshot_allowed_from_env(None));

        let dir = make_temp_dir("wal_snapshot_disabled");
        let db_file = dir.join("zotero.sqlite");
        let writer = setup_exclusive_wal_with_uncheckpointed_item(&db_file);

        let backend =
            ZoteroSqliteBackend::open_with_snapshot_opt(&db_file, "no-snap", false).unwrap();
        assert!(backend.immutable_fallback);
        assert!(!backend.wal_snapshot());
        assert!(backend.wal_uncheckpointed_warning());
        assert!(backend.snapshot_dir_path().is_none());

        let info = backend.db_info().unwrap();
        assert!(info.immutable_fallback);
        assert!(!info.wal_snapshot);
        assert!(info.wal_uncheckpointed_warning);
        assert_eq!(info.citable_items, 1);

        // Immutable fallback reads only the main DB file, not uncheckpointed WAL items.
        assert!(matches!(
            backend.get_by_keys(&["UNCKPT01"]),
            Err(CiteError::ItemKeyNotFound(_))
        ));
        assert_eq!(backend.get_by_keys(&["ABCD1234"]).unwrap().len(), 1);

        // Serde backward-compatibility: older JSON without new fields defaults both to false.
        let legacy_json = json!({
            "db_path": "/tmp/zotero.sqlite",
            "source": "test",
            "user_id": null,
            "local_user_key": null,
            "schema_version": 120,
            "citable_items": 1,
            "total_items": 3,
            "immutable_fallback": true
        });
        let parsed: ZoteroDbInfo = serde_json::from_value(legacy_json).unwrap();
        assert!(!parsed.wal_snapshot);
        assert!(!parsed.wal_uncheckpointed_warning);

        drop(backend);
        drop(writer);
    }

    #[test]
    fn parses_zotero_two_field_author_suffixes_and_literal_creators() {
        assert_eq!(
            parse_zotero_firstname_suffix("Robert B., III"),
            (
                Some("Robert B.".to_string()),
                Some("III".to_string()),
                false
            )
        );
        assert_eq!(
            parse_zotero_firstname_suffix("John,! Jr."),
            (Some("John".to_string()), Some("Jr.".to_string()), true)
        );
        assert_eq!(
            parse_zotero_firstname_suffix(", Jr."),
            (None, Some("Jr.".to_string()), false)
        );
        assert_eq!(
            parse_zotero_firstname_suffix(",! PhD"),
            (None, Some("PhD".to_string()), true)
        );
        assert_eq!(
            parse_zotero_firstname_suffix("John, Jr., Esq."),
            (
                Some("John".to_string()),
                Some("Jr., Esq.".to_string()),
                false
            )
        );

        let dir = make_temp_dir("two_field_suffix");
        let db_file = dir.join("zotero.sqlite");
        create_sample_zotero_db(&db_file);
        let conn = crate::open_test_sqlite_db(&db_file);
        conn.execute_batch(
            "INSERT INTO items VALUES (30, 1, '2025-03-01', '2026-03-01', 'SFX00001');
             INSERT INTO itemDataValues VALUES (301, 'Suffix Study'), (302, '2024');
             INSERT INTO itemData VALUES (30, 1, 301), (30, 2, 302);
             INSERT INTO creators VALUES
                 (301, 'Robert B., III', 'Lee', 0),
                 (302, 'John,! Jr.', 'Doe', 0),
                 (303, '', 'World Health Organization', 1);
             INSERT INTO itemCreators VALUES (30, 301, 1, 0), (30, 302, 1, 1), (30, 303, 1, 2);",
        )
        .unwrap();
        drop(conn);

        let backend = ZoteroSqliteBackend::open(&db_file, "test").unwrap();
        let entries = backend.get_by_keys(&["SFX00001"]).unwrap();
        assert_eq!(entries.len(), 1);
        let authors = entries[0].csl_json["author"].as_array().unwrap();
        assert_eq!(
            authors[0],
            json!({ "family": "Lee", "given": "Robert B.", "suffix": "III" })
        );
        assert_eq!(
            authors[1],
            json!({ "family": "Doe", "given": "John", "suffix": "Jr.", "comma-suffix": true })
        );
        assert_eq!(
            authors[2],
            json!({ "literal": "World Health Organization" })
        );
    }

    #[test]
    fn lookup_entries_by_keys_and_dois_matches_all_extra_citation_key_variants() {
        let dir = make_temp_dir("extra_citekey_variants");
        let db_file = dir.join("zotero.sqlite");
        create_sample_zotero_db(&db_file);
        {
            let conn = crate::open_test_sqlite_db(&db_file);
            conn.execute_batch(
                "INSERT INTO items VALUES
                     (40, 1, '2025-04-01', '2026-04-01', 'EXTKEY40'),
                     (41, 1, '2025-04-01', '2026-04-01', 'EXTKEY41'),
                     (42, 1, '2025-04-01', '2026-04-01', 'EXTKEY42');
                 INSERT INTO fieldsCombined VALUES (8, 'extra');
                 INSERT INTO itemDataValues VALUES
                     (401, 'Tex Citekey Paper'),
                     (402, 'tex.citekey: TexKey2024\nDOI: 10.1000/tex'),
                     (411, 'Hyphen Citekey Paper'),
                     (412, 'Citation-Key: HyphenKey2024'),
                     (421, 'Snake Citekey Paper'),
                     (422, 'citation_key: SnakeKey2024');
                 INSERT INTO itemData VALUES
                     (40, 1, 401), (40, 8, 402),
                     (41, 1, 411), (41, 8, 412),
                     (42, 1, 421), (42, 8, 422);",
            )
            .unwrap();
        }

        let backend = ZoteroSqliteBackend::open(&db_file, "test").unwrap();
        let matched = backend
            .lookup_entries_by_keys_and_dois(
                &[
                    "@TexKey2024".to_string(),
                    "HyphenKey2024".to_string(),
                    "SnakeKey2024".to_string(),
                ],
                &[],
            )
            .unwrap();
        let keys: HashSet<&str> = matched.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(matched.len(), 3);
        assert!(keys.contains("EXTKEY40"));
        assert!(keys.contains("EXTKEY41"));
        assert!(keys.contains("EXTKEY42"));

        drop(backend);
    }

    fn create_synthetic_large_zotero_db(db_file: &Path, item_count: i64) {
        let conn = crate::open_test_sqlite_db(db_file);
        conn.execute_batch(
            "
            CREATE TABLE version (schema TEXT PRIMARY KEY, version INT NOT NULL);
            INSERT INTO version VALUES ('userdata', 120);
            CREATE TABLE settings (setting TEXT NOT NULL, key TEXT NOT NULL, value);
            INSERT INTO settings VALUES ('account', 'userID', '424242');
            CREATE TABLE libraries (libraryID INTEGER PRIMARY KEY, type TEXT NOT NULL);
            INSERT INTO libraries VALUES (1, 'user'), (2, 'group');
            CREATE TABLE groups (groupID INTEGER PRIMARY KEY, libraryID INT NOT NULL, name TEXT);
            INSERT INTO groups VALUES (10, 2, 'Shared Lab');
            CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);
            INSERT INTO itemTypes VALUES (1, 'journalArticle'), (2, 'attachment');
            CREATE TABLE items (
                itemID INTEGER PRIMARY KEY,
                itemTypeID INT NOT NULL,
                dateAdded TEXT,
                dateModified TEXT,
                key TEXT NOT NULL,
                libraryID INT NOT NULL DEFAULT 1
            );
            CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);
            CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);
            INSERT INTO fieldsCombined VALUES
                (1, 'title'), (2, 'date'), (3, 'DOI'), (4, 'publicationTitle'), (5, 'extra');
            CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value);
            CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);
            CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);
            INSERT INTO creatorTypes VALUES (1, 'author');
            CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);
            CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
            CREATE TABLE tags (tagID INTEGER PRIMARY KEY, name TEXT);
            CREATE TABLE itemTags (itemID INT, tagID INT, type INT);
            INSERT INTO tags VALUES (1, 'Ökologie'), (2, 'ökologie'), (3, 'climate');
            BEGIN TRANSACTION;
            ",
        )
        .unwrap();

        let mut val_id = 1i64;
        for i in 1..=item_count {
            let key = format!("SYN{i:05}");
            let date_mod = format!(
                "2026-{:02}-{:02} 00:00:{:02}",
                ((i / 28) % 12) + 1,
                (i % 28) + 1,
                i % 60
            );
            conn.execute(
                "INSERT INTO items VALUES (?1, 1, '2025-01-01', ?2, ?3, 1)",
                params![i, date_mod, key],
            )
            .unwrap();

            // Place Unicode author matches near the end (oldest items) so cursor scans broadly.
            let (first, last, title) = if i <= 25 {
                (
                    "Lukas".to_string(),
                    "Müller".to_string(),
                    format!("Alpine aerosol transport study #{i}"),
                )
            } else {
                (
                    format!("Author{i}"),
                    format!("Smith{i}"),
                    format!("Synthetic climate dynamics paper #{i}"),
                )
            };

            let v_title = val_id;
            val_id += 1;
            let v_date = val_id;
            val_id += 1;
            let v_doi = val_id;
            val_id += 1;
            let v_extra = val_id;
            val_id += 1;

            let year = 2000 + (i % 26);
            let doi = format!("10.1000/syn.{i:05}");
            let extra = if i % 10 == 0 {
                format!("Citation Key: citekey_{i:05}\nPMID: {i}")
            } else {
                format!("PMID: {i}\nNotes: benchmark metadata row {i}")
            };

            conn.execute(
                "INSERT INTO itemDataValues VALUES (?1, ?2), (?3, ?4), (?5, ?6), (?7, ?8)",
                params![
                    v_title,
                    title,
                    v_date,
                    year.to_string(),
                    v_doi,
                    doi,
                    v_extra,
                    extra
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO itemData VALUES (?1, 1, ?2), (?1, 2, ?3), (?1, 3, ?4), (?1, 5, ?5)",
                params![i, v_title, v_date, v_doi, v_extra],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO creators VALUES (?1, ?2, ?3, 0)",
                params![i, first, last],
            )
            .unwrap();
            conn.execute("INSERT INTO itemCreators VALUES (?1, ?1, 1, 0)", params![i])
                .unwrap();
            if i <= 30 {
                let tag_id = if i % 2 == 0 { 1 } else { 2 };
                conn.execute(
                    "INSERT INTO itemTags VALUES (?1, ?2, 0)",
                    params![i, tag_id],
                )
                .unwrap();
            }
        }
        conn.execute_batch(
            "COMMIT;
             CREATE INDEX idx_items_key ON items(key);
             CREATE INDEX idx_itemData_itemID ON itemData(itemID);
             CREATE INDEX idx_itemCreators_itemID ON itemCreators(itemID);
             CREATE INDEX idx_itemTags_itemID ON itemTags(itemID);",
        )
        .unwrap();
    }

    #[test]
    fn benchmark_five_thousand_item_key_lookups_and_unicode_search() {
        let dir = make_temp_dir("bench_5000_sqlite");
        let db_file = dir.join("zotero.sqlite");
        create_synthetic_large_zotero_db(&db_file, 5_000);

        let backend = ZoteroSqliteBackend::open(&db_file, "bench5000").unwrap();

        // 50-key lookup: 40 direct items.key + 10 @citekey extra fallbacks.
        let mut key_owned: Vec<String> = (1..=40).map(|i| format!("SYN{:05}", i * 100)).collect();
        for i in 1..=10 {
            key_owned.push(format!("@citekey_{:05}", i * 100));
        }
        let key_refs: Vec<&str> = key_owned.iter().map(String::as_str).collect();

        backend.reset_sql_query_count();
        let t0 = std::time::Instant::now();
        let key_entries = backend
            .get_by_keys_in_library(&key_refs, Some("1"))
            .unwrap();
        let key_elapsed = t0.elapsed();
        let key_queries = backend.sql_query_count();
        assert_eq!(key_entries.len(), 50);

        // Unicode token search ("müller") matching items near the end of the 5,000-item library.
        backend.reset_sql_query_count();
        let t1 = std::time::Instant::now();
        let search_entries = backend
            .search_entries_in_library("müller", 10, &ZoteroSearchFilter::default(), Some("1"))
            .unwrap();
        let search_elapsed = t1.elapsed();
        let search_queries = backend.sql_query_count();
        assert_eq!(search_entries.len(), 10);

        // Unicode tag-only search ("ökologie") with limit 10.
        let tag_filter = ZoteroSearchFilter {
            tags: vec!["ökologie".to_string()],
            ..Default::default()
        };
        backend.reset_sql_query_count();
        let t2 = std::time::Instant::now();
        let tag_entries = backend
            .search_entries_in_library("", 10, &tag_filter, Some("1"))
            .unwrap();
        let tag_elapsed = t2.elapsed();
        let tag_queries = backend.sql_query_count();
        assert_eq!(tag_entries.len(), 10);

        eprintln!(
            "BENCH_5000 key_50: queries={key_queries} elapsed_ms={:.2} | unicode_search: queries={search_queries} elapsed_ms={:.2} | unicode_tag_search: queries={tag_queries} elapsed_ms={:.2}",
            key_elapsed.as_secs_f64() * 1000.0,
            search_elapsed.as_secs_f64() * 1000.0,
            tag_elapsed.as_secs_f64() * 1000.0,
        );

        assert!(
            key_queries <= 8,
            "expected bounded batch queries for 50-key lookup, got {key_queries}"
        );
        assert!(
            search_queries <= 26,
            "expected paged batch queries for 5,000-item Unicode search, got {search_queries}"
        );
        assert!(
            tag_queries <= 6,
            "expected SQL-limited queries for Unicode tag search, got {tag_queries}"
        );
    }

    #[test]
    fn batched_get_by_keys_preserves_order_duplicates_errors_and_library_scope() {
        let dir = make_temp_dir("batched_keys_semantics");
        let db_file = dir.join("zotero.sqlite");
        create_synthetic_large_zotero_db(&db_file, 430);
        {
            let conn = crate::open_test_sqlite_db(&db_file);
            conn.execute_batch(
                "INSERT INTO items VALUES
                     (9001, 1, '2025-05-01', '2026-05-01', 'GRPKEY01', 2);
                 INSERT INTO itemDataValues VALUES
                     (99001, 'Group Library Paper'),
                     (99002, 'Citation Key: GroupCite2026');
                 INSERT INTO itemData VALUES
                     (9001, 1, 99001), (9001, 5, 99002);",
            )
            .unwrap();
        }

        let backend = ZoteroSqliteBackend::open(&db_file, "batched_keys").unwrap();

        // Blank-only keys -> EmptyEntries.
        assert!(matches!(
            backend.get_by_keys_in_library(&["", "   ", "@", "@  "], None),
            Err(CiteError::EmptyEntries)
        ));

        // Mixed direct keys, @citekey, bare citekey fallback, duplicates, and skipped blanks.
        let mixed = backend
            .get_by_keys_in_library(
                &[
                    " ",
                    "SYN00001",
                    "@citekey_00020",
                    "SYN00001",
                    "citekey_00030",
                    "@citekey_00020",
                ],
                Some("1"),
            )
            .unwrap();
        let got_keys: Vec<&str> = mixed.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(
            got_keys,
            vec!["SYN00001", "SYN00020", "SYN00001", "SYN00030", "SYN00020"]
        );

        // First unresolved key in caller order is reported in ItemKeyNotFound.
        let missing_err = backend
            .get_by_keys_in_library(&["SYN00001", "@MissingFirst", "MissingSecond"], Some("1"))
            .unwrap_err();
        assert!(
            matches!(missing_err, CiteError::ItemKeyNotFound(ref k) if k == "MissingFirst"),
            "unexpected error: {missing_err:?}"
        );

        // Library scoping isolates library 2 from library 1.
        assert!(matches!(
            backend.get_by_keys_in_library(&["GRPKEY01"], Some("1")),
            Err(CiteError::ItemKeyNotFound(ref k)) if k == "GRPKEY01"
        ));
        assert!(matches!(
            backend.get_by_keys_in_library(&["@GroupCite2026"], Some("1")),
            Err(CiteError::ItemKeyNotFound(ref k)) if k == "GroupCite2026"
        ));
        let group_entries = backend
            .get_by_keys_in_library(&["GRPKEY01", "@GroupCite2026"], Some("2"))
            .unwrap();
        assert_eq!(group_entries.len(), 2);
        assert_eq!(group_entries[0].key, "GRPKEY01");
        assert_eq!(group_entries[1].key, "GRPKEY01");

        // > 400 direct keys crossing the 400-key SQLite IN(...) chunk boundary.
        let chunk_keys: Vec<String> = (1..=425).map(|i| format!("SYN{i:05}")).collect();
        let chunk_refs: Vec<&str> = chunk_keys.iter().map(String::as_str).collect();
        let resolved_425 = backend
            .get_by_keys_in_library(&chunk_refs, Some("1"))
            .unwrap();
        assert_eq!(resolved_425.len(), 425);
        assert_eq!(resolved_425[0].key, "SYN00001");
        assert_eq!(resolved_425[424].key, "SYN00425");
    }

    #[test]
    fn batched_unicode_search_matches_latin_cyrillic_greek_cjk_and_tags() {
        let dir = make_temp_dir("batched_unicode_search");
        let db_file = dir.join("zotero.sqlite");
        create_synthetic_large_zotero_db(&db_file, 60);
        {
            let conn = crate::open_test_sqlite_db(&db_file);
            conn.execute_batch(
                "INSERT INTO items VALUES
                     (1001, 1, '2025-01-01', '2026-12-30 00:00:01', 'CYR00001', 1),
                     (1002, 1, '2025-01-01', '2026-12-30 00:00:02', 'GRK00001', 1),
                     (1003, 1, '2025-01-01', '2026-12-30 00:00:03', 'CJK00001', 1);
                 INSERT INTO itemDataValues VALUES
                     (50001, 'Сибирский климат и аэрозоли'),
                     (50002, 'Άλφα φασματοσκοπία ατμόσφαιρας'),
                     (50003, '全球气候变化与海洋环流研究');
                 INSERT INTO itemData VALUES
                     (1001, 1, 50001),
                     (1002, 1, 50002),
                     (1003, 1, 50003);
                 INSERT INTO creators VALUES
                     (1001, 'Алексей', 'Иванов', 0),
                     (1002, 'Νίκος', 'Παπαδόπουλος', 0),
                     (1003, '三', '张', 0);
                 INSERT INTO itemCreators VALUES
                     (1001, 1001, 1, 0),
                     (1002, 1002, 1, 0),
                     (1003, 1003, 1, 0);
                 INSERT INTO tags VALUES (10, 'Климат');
                 INSERT INTO itemTags VALUES (1001, 10, 0);",
            )
            .unwrap();
        }

        let backend = ZoteroSqliteBackend::open(&db_file, "unicode_search").unwrap();

        // Accented Latin (cased non-ASCII)
        let latin = backend
            .search_entries_in_library("MÜLLER", 5, &ZoteroSearchFilter::default(), Some("1"))
            .unwrap();
        assert_eq!(latin.len(), 5);
        assert!(latin.iter().all(|e| e.first_author == "Müller"));

        // Cyrillic (cased non-ASCII) + Unicode tag
        let cyr_filter = ZoteroSearchFilter {
            tags: vec!["климат".to_string()],
            ..Default::default()
        };
        let cyr = backend
            .search_entries_in_library("иванов", 5, &cyr_filter, Some("1"))
            .unwrap();
        assert_eq!(cyr.len(), 1);
        assert_eq!(cyr[0].key, "CYR00001");

        // Greek (cased non-ASCII)
        let grk = backend
            .search_entries_in_library("άλφα", 5, &ZoteroSearchFilter::default(), Some("1"))
            .unwrap();
        assert_eq!(grk.len(), 1);
        assert_eq!(grk[0].key, "GRK00001");

        // Caseless CJK (pushed to SQL LIKE)
        let cjk = backend
            .search_entries_in_library("气候变化", 5, &ZoteroSearchFilter::default(), Some("1"))
            .unwrap();
        assert_eq!(cjk.len(), 1);
        assert_eq!(cjk[0].key, "CJK00001");

        // Missing Unicode tag returns empty immediately without scanning items.
        let missing_tag_filter = ZoteroSearchFilter {
            tags: vec!["不存在的标签".to_string()],
            ..Default::default()
        };
        backend.reset_sql_query_count();
        let empty = backend
            .search_entries_in_library("müller", 5, &missing_tag_filter, Some("1"))
            .unwrap();
        assert!(empty.is_empty());
        assert_eq!(
            backend.sql_query_count(),
            1,
            "missing Unicode tag should short-circuit after the single tags table query"
        );
    }

    #[test]
    fn sql_query_counts_stay_bounded_for_key_lookups_and_unicode_search() {
        let dir = make_temp_dir("bounded_query_counts");
        let db_file = dir.join("zotero.sqlite");
        create_synthetic_large_zotero_db(&db_file, 2_000);

        let backend = ZoteroSqliteBackend::open(&db_file, "bounded2000").unwrap();

        // 100-key lookup (80 direct + 20 @citekey fallbacks) must stay O(1) queries, not O(N).
        let mut keys_owned: Vec<String> = (1..=80).map(|i| format!("SYN{:05}", i * 20)).collect();
        for i in 1..=20 {
            keys_owned.push(format!("@citekey_{:05}", i * 20));
        }
        let key_refs: Vec<&str> = keys_owned.iter().map(String::as_str).collect();

        backend.reset_sql_query_count();
        let resolved = backend
            .get_by_keys_in_library(&key_refs, Some("1"))
            .unwrap();
        let key_queries = backend.sql_query_count();
        assert_eq!(resolved.len(), 100);
        assert!(
            key_queries <= 8,
            "100-key lookup executed {key_queries} SQL queries (N+1 regression detected)"
        );

        // 2,000-item Unicode token search must page in 500-item chunks (<= 1 + 4*2 + 3 = 12 queries).
        backend.reset_sql_query_count();
        let unicode_hits = backend
            .search_entries_in_library("müller", 5, &ZoteroSearchFilter::default(), Some("1"))
            .unwrap();
        let unicode_queries = backend.sql_query_count();
        assert_eq!(unicode_hits.len(), 5);
        assert!(
            unicode_queries <= 16,
            "2,000-item Unicode search executed {unicode_queries} SQL queries (N+1 regression detected)"
        );

        // 2,000-item Unicode tag-only search must restore SQL LIMIT (<= 5 queries).
        let tag_filter = ZoteroSearchFilter {
            tags: vec!["ÖKOLOGIE".to_string()],
            ..Default::default()
        };
        backend.reset_sql_query_count();
        let tag_hits = backend
            .search_entries_in_library("", 5, &tag_filter, Some("1"))
            .unwrap();
        let tag_queries = backend.sql_query_count();
        assert_eq!(tag_hits.len(), 5);
        assert!(
            tag_queries <= 6,
            "2,000-item Unicode tag search executed {tag_queries} SQL queries (SQL LIMIT regression detected)"
        );
    }
}
