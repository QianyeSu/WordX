use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Deref;
use std::sync::OnceLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, EditableCluster, FieldSpan, PatchSet, RunBuilder, escape_xml_attr,
    escape_xml_text, extract_editable_clusters_with_context, extract_para_style_template,
    space_preserve_attr, verify_well_formed_xml,
};

use crate::edit::{ParaSelector, resolve_paragraph};
use crate::layout::section_usable_width_twips_at_offset;
use crate::merge::{is_revision_id_element, sync_root_xmlns};
use crate::template::ensure_part_xmlns;
use crate::track::{
    build_cluster_edit_replacement, build_run_with_rpr_xml, cluster_base_rpr, cluster_byte_span,
    cluster_rpr_at, cluster_run_offsets, emit_cluster_slice,
};
use crate::{EditOptions, ReviewError, TrackChangeBuilder};

enum CachedRegex {
    Static(&'static Regex),
    Owned(Regex),
}

impl Deref for CachedRegex {
    type Target = Regex;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Static(re) => re,
            Self::Owned(re) => re,
        }
    }
}

fn fig_table_compound_after_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?|\s*[\(（][a-zA-Z]+(?:[–—-][a-zA-Z]+)?[\)）])?\s*(?:[–~～,、，]|-|至|到|\bto\b|\band\b|和|与|及|&)\s*(?:(?i:and)\s+|和\s*)?(?:[Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+|[Ss]?\d+)",
        )
        .ok()
    })
    .as_ref()
}

fn eq_trailing_paren_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^([\(（])\s*([Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+|[Ss]?\d+)\s*([\)）])$",
        )
        .ok()
    })
    .as_ref()
}

// ---------------------------------------------------------------------------
// Core label, numbering mode, and options
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NumberingMode {
    #[default]
    Auto,
    Flat,
    Chapter,
}

impl NumberingMode {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Ok(Self::Auto),
            "flat" => Ok(Self::Flat),
            "chapter" | "hierarchical" => Ok(Self::Chapter),
            other => Err(ReviewError::Edit(format!(
                "unknown numbering mode '{other}' (expected auto|flat|chapter)"
            ))),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Flat => "flat",
            Self::Chapter => "chapter",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LabelKey {
    pub chapter: Option<String>,
    pub sep: Option<char>,
    pub seq: usize,
}

impl LabelKey {
    pub fn flat(seq: usize) -> Self {
        Self {
            chapter: None,
            sep: None,
            seq,
        }
    }

    pub fn chaptered(chapter: impl Into<String>, sep: char, seq: usize) -> Self {
        Self {
            chapter: Some(chapter.into()),
            sep: Some(sep),
            seq,
        }
    }

    /// Parses `"4"`, `"S4"`, `"1-2"`, `"1–2"`, `"1.2"`, `"S1-2"`, `"A-2"`, `"A.2"`, `"A2"`.
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        let mut s = raw.trim();
        if s.is_empty() {
            return Err(ReviewError::Edit("empty label key".to_string()));
        }
        // Strip leading S/s supplementary marker when followed by digit (e.g. S4, S1-2)
        let bytes = s.as_bytes();
        if bytes.len() >= 2 && (bytes[0] == b'S' || bytes[0] == b's') && bytes[1].is_ascii_digit() {
            s = &s[1..];
        }

        static CHAP_SEP_RE: OnceLock<Option<Regex>> = OnceLock::new();
        if let Some(chap_sep_re) = CHAP_SEP_RE
            .get_or_init(|| {
                Regex::new(r"^([A-Za-z]+|\d+)([-–\u{2010}\u{2011}\u{2212}\.])(\d+)$").ok()
            })
            .as_ref()
            && let Some(caps) = chap_sep_re.captures(s)
            && let (Some(ch_m), Some(sep_m), Some(seq_m)) = (caps.get(1), caps.get(2), caps.get(3))
        {
            let ch = ch_m.as_str();
            let sep = sep_m.as_str().chars().next().unwrap_or('-');
            let seq = seq_m
                .as_str()
                .parse::<usize>()
                .map_err(|_| ReviewError::Edit(format!("invalid sequence number in '{raw}'")))?;
            return Ok(Self::chaptered(ch, sep, seq));
        }

        static ALPHA_DIGITS_RE: OnceLock<Option<Regex>> = OnceLock::new();
        if let Some(alpha_digits_re) = ALPHA_DIGITS_RE
            .get_or_init(|| Regex::new(r"^([A-Za-z]+)(\d+)$").ok())
            .as_ref()
            && let Some(caps) = alpha_digits_re.captures(s)
            && let (Some(ch_m), Some(seq_m)) = (caps.get(1), caps.get(2))
        {
            let ch = ch_m.as_str();
            let seq = seq_m
                .as_str()
                .parse::<usize>()
                .map_err(|_| ReviewError::Edit(format!("invalid sequence number in '{raw}'")))?;
            return Ok(Self::chaptered(ch, '-', seq));
        }

        let seq = s
            .parse::<usize>()
            .map_err(|_| ReviewError::Edit(format!("invalid figure/table/eq label '{raw}'")))?;
        Ok(Self::flat(seq))
    }

    pub fn norm_key(&self) -> (Option<String>, usize) {
        (
            self.chapter.as_ref().map(|c| c.to_ascii_uppercase()),
            self.seq,
        )
    }

    pub fn format_with_sep(&self, sep_override: Option<char>) -> String {
        if let Some(ref ch) = self.chapter {
            let sep = sep_override.or(self.sep).unwrap_or('-');
            format!("{ch}{sep}{}", self.seq)
        } else {
            self.seq.to_string()
        }
    }

    pub fn canonical_id(&self) -> String {
        let normalized_sep = self.sep.map(|c| {
            if matches!(c, '–' | '\u{2010}' | '\u{2011}' | '\u{2212}') {
                '-'
            } else {
                c
            }
        });
        self.format_with_sep(normalized_sep)
    }

    fn bookmark_suffix(&self) -> String {
        if let Some(ref ch) = self.chapter {
            format!("{}_{}", ch.to_ascii_uppercase(), self.seq)
        } else {
            self.seq.to_string()
        }
    }
}

fn split_chapter_sep_tail(raw_id: &str) -> (usize, &str) {
    let after_sep = if let Some((sep_pos, sep_ch)) = raw_id
        .char_indices()
        .rfind(|&(_, c)| matches!(c, '-' | '–' | '\u{2010}' | '\u{2011}' | '\u{2212}' | '.'))
    {
        sep_pos + sep_ch.len_utf8()
    } else {
        raw_id.chars().next().map_or(0, char::len_utf8)
    };
    (after_sep, &raw_id[after_sep..])
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct XrefOptions {
    #[serde(default)]
    pub numbering: NumberingMode,
    #[serde(default)]
    pub chapter: Option<String>,
    #[serde(default)]
    pub custom_label: Option<String>,
}

// ---------------------------------------------------------------------------
// Scopes, blocks, and reports
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FigureScope {
    Main,
    ExtendedData,
    Supplementary,
}

impl FigureScope {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "main" | "" => Ok(Self::Main),
            "extended" | "extended_data" | "extended-data" | "ed" => Ok(Self::ExtendedData),
            "supplementary" | "supp" | "s" => Ok(Self::Supplementary),
            other => Err(ReviewError::Edit(format!(
                "unknown figure scope '{other}' (expected main|extended_data|supplementary)"
            ))),
        }
    }

    fn seq_identifier(self) -> &'static str {
        match self {
            FigureScope::Main => "Figure",
            FigureScope::ExtendedData => "ExtendedDataFigure",
            FigureScope::Supplementary => "SupplementaryFigure",
        }
    }

    fn bookmark_name(self, key: &LabelKey) -> String {
        let suffix = key.bookmark_suffix();
        match self {
            FigureScope::Main => format!("_RefWordxFig{suffix}"),
            FigureScope::ExtendedData => format!("_RefWordxEDFig{suffix}"),
            FigureScope::Supplementary => format!("_RefWordxSuppFig{suffix}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FigureBlock {
    pub number: usize,
    #[serde(default)]
    pub label: String,
    pub drawing_para: Option<usize>,
    pub caption_para: usize,
    #[serde(default)]
    pub secondary_caption_para: Option<usize>,
    pub span: ByteSpan,
    pub bookmark_name: Option<String>,
    pub seq_field_idx: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenumberEdit {
    pub para_index: usize,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DanglingRef {
    pub para_index: usize,
    pub text: String,
    pub missing_number: Option<usize>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FigureSyncReport {
    pub scope: FigureScope,
    #[serde(default)]
    pub numbering_mode: String,
    pub figures_detected: usize,
    pub number_mapping: Vec<(usize, usize)>,
    #[serde(default)]
    pub label_mapping: Vec<(String, String)>,
    pub replacements: usize,
    pub paragraphs_modified: usize,
    pub changes: Vec<RenumberEdit>,
    pub dangling_refs: Vec<DanglingRef>,
    pub native_xrefs_updated: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FigureReorderReport {
    pub scope: FigureScope,
    pub deleted: Vec<usize>,
    #[serde(default)]
    pub deleted_labels: Vec<String>,
    pub physical_order_before: Vec<usize>,
    #[serde(default)]
    pub physical_labels_before: Vec<String>,
    pub sync: FigureSyncReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XrefEntry {
    pub kind: String,
    pub field_index: usize,
    pub para_index: Option<usize>,
    pub target: String,
    pub display_text: String,
    pub broken: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkXrefReport {
    pub scope: FigureScope,
    pub captions_linked: usize,
    pub prose_refs_linked: usize,
    pub bookmarks_created: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XrefSyncReport {
    pub seq_updated: usize,
    pub ref_updated: usize,
    #[serde(default)]
    pub pageref_updated: usize,
    pub broken_refs: Vec<DanglingRef>,
}

/// An unreferenced figure, table, or equation caption detected in `word/document.xml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrphanCaption {
    /// Entity kind (`"figure"`, `"table"`, or `"equation"`).
    pub kind: String,
    /// Normalized caption label (e.g. `"Figure 2"`, `"Extended Data Figure 1"`, `"Table S1"`, `"Eq. (3)"`).
    pub label: String,
    /// 0-based paragraph index of the primary caption.
    pub para_idx: usize,
    /// Truncated caption snippet for diagnostics.
    pub snippet: String,
}

// ---------------------------------------------------------------------------
// Guards, prefix classification, and bilingual/Chinese caption helpers
// ---------------------------------------------------------------------------

const CHINESE_PROSE_STARTERS: &[&str] = &[
    "展示", "显示", "给出", "表明", "说明", "列出", "反映", "比较", "对比", "揭示", "描述", "总结",
    "指出", "证实", "中", "为", "是", "可见", "可以", "所示", "如下", "说",
];

const BAD_PREV_CHARS_TU: &[char] = &[
    '试', '企', '意', '妄', '贪', '力', '宏', '蓝', '地', '拼', '构', '抠', '截', '草', '版',
];

const BAD_PREV_CHARS_BIAO: &[char] = &[
    '代', '仪', '手', '钟', '发', '外', '腕', '秒', '怀', '地', '电', '水', '气', '晴',
];

const BAD_PREV_CHARS_SHI: &[char] = &[
    '方', '模', '形', '格', '正', '样', '仪', '款', '制', '程', '算', '立', '招', '架',
];

fn starts_with_cjk_body_verb(tail: &str) -> bool {
    let t = tail.trim_start();
    CHINESE_PROSE_STARTERS.iter().any(|p| t.starts_with(p))
}

fn is_cjk_prefix_char(core_word: &str) -> bool {
    !core_word.is_ascii()
}

fn has_bad_prev_cjk(hay: &str, byte_idx: usize, extra_prefix: &str, bad: &[char]) -> bool {
    if !extra_prefix.trim().is_empty() {
        return false;
    }
    if let Some(prev) = hay[..byte_idx].chars().next_back() {
        bad.contains(&prev)
    } else {
        false
    }
}

fn followed_by_file_ext(after: &str) -> bool {
    if !after.starts_with('.') {
        return false;
    }
    let rest = &after[1..];
    let ext_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
    if !(2..=5).contains(&ext_len) {
        return false;
    }
    let next = rest.as_bytes().get(ext_len).copied();
    !matches!(
        next,
        Some(b'0'..=b'9') | Some(b'A'..=b'Z') | Some(b'a'..=b'z')
    )
}

fn has_english_word_boundary(hay: &str, byte_idx: usize) -> bool {
    match hay[..byte_idx].chars().next_back() {
        None => true,
        Some(c) => !(c.is_ascii_alphanumeric() || c == '_'),
    }
}

fn is_caption_tail_valid(
    after_num: &str,
    is_chinese: bool,
    has_seq: bool,
    has_drawing_or_table: bool,
) -> bool {
    if has_seq || has_drawing_or_table {
        return true;
    }
    let trimmed = after_num.trim();
    if trimmed.is_empty() {
        return true;
    }
    let first_non_ws = after_num.trim_start().chars().next();
    if matches!(
        first_non_ws,
        Some('|')
            | Some('.')
            | Some(':')
            | Some('：')
            | Some('—')
            | Some('–')
            | Some('、')
            | Some('(')
            | Some('（')
            | Some('[')
    ) {
        return true;
    }
    // Single hyphen-space ("Fig. 1 - Overview") counts as caption punctuation
    if let Some(rest_dash) = after_num.trim_start().strip_prefix('-')
        && (rest_dash.is_empty() || rest_dash.starts_with(char::is_whitespace))
    {
        return true;
    }
    if is_chinese {
        let has_leading_space = after_num.chars().next().is_some_and(char::is_whitespace);
        if has_leading_space && !starts_with_cjk_body_verb(after_num) {
            return true;
        }
    }
    false
}

fn scope_of_fig_prefix(extra_prefix: &str, s_prefix: &str) -> FigureScope {
    let lower = extra_prefix.to_ascii_lowercase();
    if lower.contains("extended")
        || lower.trim() == "ed"
        || extra_prefix.contains("扩展数据")
        || extra_prefix.contains("拓展数据")
    {
        FigureScope::ExtendedData
    } else if lower.contains("supp")
        || lower.trim() == "si"
        || !s_prefix.is_empty()
        || extra_prefix.contains('附')
        || extra_prefix.contains("补充")
    {
        FigureScope::Supplementary
    } else {
        FigureScope::Main
    }
}

fn scope_of_table_prefix(extra_prefix: &str, s_prefix: &str) -> TableScope {
    let lower = extra_prefix.to_ascii_lowercase();
    if lower.contains("extended")
        || lower.trim() == "ed"
        || extra_prefix.contains("扩展数据")
        || extra_prefix.contains("拓展数据")
    {
        TableScope::ExtendedData
    } else if lower.contains("supp")
        || lower.trim() == "si"
        || !s_prefix.is_empty()
        || extra_prefix.contains('附')
        || extra_prefix.contains("补充")
    {
        TableScope::Supplementary
    } else {
        TableScope::Main
    }
}

fn custom_core_regex_fragment(label: &str) -> String {
    let trimmed = label.trim();
    let esc = regex::escape(trimmed);
    if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_alphabetic()) {
        format!("(?i:{esc}s?\\.?)")
    } else {
        esc
    }
}

// ---------------------------------------------------------------------------
// Group-aware mapping & chapter/flat expression rewriting
// ---------------------------------------------------------------------------

fn resolve_numbering_mode(requested: NumberingMode, detected_labels: &[LabelKey]) -> NumberingMode {
    match requested {
        NumberingMode::Flat => NumberingMode::Flat,
        NumberingMode::Chapter => NumberingMode::Chapter,
        NumberingMode::Auto => {
            if detected_labels.iter().any(|l| l.chapter.is_some()) {
                NumberingMode::Chapter
            } else {
                NumberingMode::Flat
            }
        }
    }
}

fn compute_group_mapping(
    labels: &[LabelKey],
    mode: NumberingMode,
) -> (
    HashMap<(Option<String>, usize), LabelKey>,
    Vec<(usize, usize)>,
    Vec<(String, String)>,
) {
    let mut map: HashMap<(Option<String>, usize), LabelKey> = HashMap::new();
    let mut num_pairs = Vec::with_capacity(labels.len());
    let mut label_pairs = Vec::with_capacity(labels.len());
    let mut counters: HashMap<Option<String>, usize> = HashMap::new();

    for old_lbl in labels {
        let group_key = match mode {
            NumberingMode::Chapter => old_lbl.chapter.as_ref().map(|c| c.to_ascii_uppercase()),
            NumberingMode::Flat | NumberingMode::Auto => None,
        };
        let next_seq = {
            let entry = counters.entry(group_key).or_insert(0);
            *entry += 1;
            *entry
        };
        let new_lbl = match mode {
            NumberingMode::Chapter => {
                if let Some(ref ch) = old_lbl.chapter {
                    LabelKey::chaptered(ch.clone(), old_lbl.sep.unwrap_or('-'), next_seq)
                } else {
                    LabelKey::flat(next_seq)
                }
            }
            NumberingMode::Flat | NumberingMode::Auto => LabelKey::flat(next_seq),
        };
        map.insert(old_lbl.norm_key(), new_lbl.clone());
        num_pairs.push((old_lbl.seq, new_lbl.seq));
        label_pairs.push((old_lbl.canonical_id(), new_lbl.canonical_id()));
    }
    (map, num_pairs, label_pairs)
}

fn join_formatted_range_parts(parts: &[String], chinese_style: bool) -> String {
    match parts {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => {
            if chinese_style {
                format!("{first}和{second}")
            } else {
                format!("{first} and {second}")
            }
        }
        [init @ .., last] => {
            if chinese_style {
                format!("{}和{last}", init.join("、"))
            } else {
                format!("{}, and {last}", init.join(", "))
            }
        }
    }
}

fn format_flat_list_and_ranges(
    nums: &[usize],
    prefix: &str,
    chinese_style: bool,
    range_sep: &str,
) -> String {
    if nums.is_empty() {
        return String::new();
    }
    if nums.len() == 1 {
        return format!("{prefix}{}", nums[0]);
    }
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < nums.len() {
        let start = nums[i];
        let mut end = start;
        while i + 1 < nums.len() && nums[i + 1] == end + 1 {
            i += 1;
            end = nums[i];
        }
        if end > start {
            parts.push(format!("{prefix}{start}{range_sep}{prefix}{end}"));
        } else {
            parts.push(format!("{prefix}{start}"));
        }
        i += 1;
    }

    join_formatted_range_parts(&parts, chinese_style)
}

fn detect_preferred_range_sep(expr: &str) -> &'static str {
    if expr.contains('至') {
        "至"
    } else if expr.contains('到') {
        "到"
    } else if expr.contains('～') {
        "～"
    } else if expr.contains('~') {
        "~"
    } else {
        "–"
    }
}

fn rewrite_flat_number_expr(
    expr: &str,
    id_map: &HashMap<(Option<String>, usize), LabelKey>,
    para_index: usize,
    full_match: &str,
    entity_name: &str,
    is_chinese: bool,
    dangling: &mut Vec<DanglingRef>,
) -> Option<String> {
    let trimmed = expr.trim();
    let s_prefix = if trimmed.starts_with('S') {
        "S"
    } else if trimmed.starts_with('s') {
        "s"
    } else {
        ""
    };

    static SINGLE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let single_re = SINGLE_RE
        .get_or_init(|| {
            Regex::new(
                r"^[Ss]?(\d+)((?:\s*[\(（][a-zA-Z]+(?:[–—-][a-zA-Z]+)?[\)）]|[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?)$",
            )
            .ok()
        })
        .as_ref()?;
    if let Some(caps) = single_re.captures(trimmed) {
        let old_n = caps.get(1)?.as_str().parse::<usize>().ok()?;
        let suffix = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        return match id_map.get(&(None, old_n)) {
            Some(new_lbl) => Some(format!("{s_prefix}{}{suffix}", new_lbl.seq)),
            None => {
                dangling.push(DanglingRef {
                    para_index,
                    text: full_match.to_string(),
                    missing_number: Some(old_n),
                    reason: format!("{entity_name} {old_n} no longer exists in document"),
                });
                None
            }
        };
    }

    static TOKEN_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let token_re = TOKEN_RE
        .get_or_init(|| {
            Regex::new(r"[Ss]?(\d+)\s*(?:[–~～\-]|至|到|\bto\b)\s*[Ss]?(\d+)|[Ss]?(\d+)").ok()
        })
        .as_ref()?;
    let mut expanded = Vec::new();
    for caps in token_re.captures_iter(trimmed) {
        if let (Some(a), Some(b)) = (caps.get(1), caps.get(2)) {
            let start = a.as_str().parse::<usize>().ok()?;
            let end = b.as_str().parse::<usize>().ok()?;
            if start <= end && end - start <= 100 {
                for n in start..=end {
                    expanded.push(n);
                }
            } else {
                expanded.push(start);
                expanded.push(end);
            }
        } else if let Some(n_m) = caps.get(3) {
            expanded.push(n_m.as_str().parse::<usize>().ok()?);
        }
    }

    let mut mapped = Vec::new();
    for old_n in expanded {
        match id_map.get(&(None, old_n)) {
            Some(new_lbl) => mapped.push(new_lbl.seq),
            None => dangling.push(DanglingRef {
                para_index,
                text: full_match.to_string(),
                missing_number: Some(old_n),
                reason: format!("{entity_name} {old_n} inside '{full_match}' was deleted"),
            }),
        }
    }

    if mapped.is_empty() {
        return None;
    }

    mapped.sort_unstable();
    mapped.dedup();
    let range_sep = detect_preferred_range_sep(trimmed);
    Some(format_flat_list_and_ranges(
        &mapped,
        s_prefix,
        is_chinese && !trimmed.contains("and"),
        range_sep,
    ))
}

fn rewrite_chapter_label_expr(
    expr: &str,
    id_map: &HashMap<(Option<String>, usize), LabelKey>,
    para_index: usize,
    full_match: &str,
    entity_name: &str,
    is_chinese: bool,
    dangling: &mut Vec<DanglingRef>,
) -> Option<String> {
    let trimmed = expr.trim();
    let s_prefix = if trimmed.starts_with('S') {
        "S"
    } else if trimmed.starts_with('s') {
        "s"
    } else {
        ""
    };

    static SINGLE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let single_re = SINGLE_RE
        .get_or_init(|| {
            Regex::new(
                r"^[Ss]?([A-Za-z]+|\d+)([-–\u{2010}\u{2011}\u{2212}\.])(\d+)((?:\s*[\(（][a-zA-Z]+(?:[–—-][a-zA-Z]+)?[\)）]|[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?)$",
            )
            .ok()
        })
        .as_ref()?;
    if let Some(caps) = single_re.captures(trimmed) {
        let ch = caps.get(1)?.as_str();
        let sep = caps.get(2)?.as_str().chars().next()?;
        let old_seq = caps.get(3)?.as_str().parse::<usize>().ok()?;
        let suffix = caps.get(4).map(|m| m.as_str()).unwrap_or("");
        let key = LabelKey::chaptered(ch, sep, old_seq);
        return match id_map.get(&key.norm_key()) {
            Some(new_lbl) => {
                let formatted = new_lbl.format_with_sep(Some(sep));
                Some(format!("{s_prefix}{formatted}{suffix}"))
            }
            None => {
                dangling.push(DanglingRef {
                    para_index,
                    text: full_match.to_string(),
                    missing_number: Some(old_seq),
                    reason: format!(
                        "{entity_name} {} no longer exists in document",
                        key.canonical_id()
                    ),
                });
                None
            }
        };
    }

    // Compound chapter expression: e.g. "1-1至1-3", "1-1–1-3", "1-1, 1-2, and 2-1"
    static PAIR_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let pair_re = PAIR_RE
        .get_or_init(|| {
            Regex::new(
                r"([Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+)\s*(?:[–~～]|-|至|到|\bto\b)\s*([Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+)|([Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+)",
            )
            .ok()
        })
        .as_ref()?;

    let mut expanded: Vec<LabelKey> = Vec::new();
    let mut had_any_token = false;
    for caps in pair_re.captures_iter(trimmed) {
        if let (Some(a), Some(b)) = (caps.get(1), caps.get(2)) {
            had_any_token = true;
            let la = LabelKey::parse(a.as_str()).ok()?;
            let lb = LabelKey::parse(b.as_str()).ok()?;
            if la.chapter.as_deref().map(str::to_ascii_uppercase)
                == lb.chapter.as_deref().map(str::to_ascii_uppercase)
                && la.seq <= lb.seq
                && lb.seq - la.seq <= 100
            {
                let ch = la.chapter.clone().unwrap_or_default();
                let sep = la.sep.unwrap_or('-');
                for seq in la.seq..=lb.seq {
                    expanded.push(LabelKey::chaptered(ch.clone(), sep, seq));
                }
            } else {
                expanded.push(la);
                expanded.push(lb);
            }
        } else if let Some(single_m) = caps.get(3) {
            had_any_token = true;
            expanded.push(LabelKey::parse(single_m.as_str()).ok()?);
        }
    }

    if !had_any_token {
        return None;
    }

    let mut mapped: Vec<(LabelKey, char)> = Vec::new();
    let mut seen_norm: HashSet<(Option<String>, usize)> = HashSet::new();
    for old_lbl in expanded {
        let orig_sep = old_lbl.sep.unwrap_or('-');
        let nk = old_lbl.norm_key();
        match id_map.get(&nk) {
            Some(new_lbl) => {
                if seen_norm.insert(new_lbl.norm_key()) {
                    mapped.push((new_lbl.clone(), orig_sep));
                }
            }
            None => dangling.push(DanglingRef {
                para_index,
                text: full_match.to_string(),
                missing_number: Some(old_lbl.seq),
                reason: format!(
                    "{entity_name} {} inside '{full_match}' was deleted",
                    old_lbl.canonical_id()
                ),
            }),
        }
    }

    if mapped.is_empty() {
        return None;
    }

    let range_sep = detect_preferred_range_sep(trimmed);
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < mapped.len() {
        let (ref start_lbl, start_sep) = mapped[i];
        let mut end_idx = i;
        while end_idx + 1 < mapped.len() {
            let (ref prev_lbl, _) = mapped[end_idx];
            let (ref next_lbl, _) = mapped[end_idx + 1];
            if prev_lbl.chapter.as_deref().map(str::to_ascii_uppercase)
                == next_lbl.chapter.as_deref().map(str::to_ascii_uppercase)
                && next_lbl.seq == prev_lbl.seq + 1
            {
                end_idx += 1;
            } else {
                break;
            }
        }
        if end_idx > i {
            let (ref end_lbl, end_sep) = mapped[end_idx];
            parts.push(format!(
                "{s_prefix}{}{range_sep}{s_prefix}{}",
                start_lbl.format_with_sep(Some(start_sep)),
                end_lbl.format_with_sep(Some(end_sep))
            ));
        } else {
            parts.push(format!(
                "{s_prefix}{}",
                start_lbl.format_with_sep(Some(start_sep))
            ));
        }
        i = end_idx + 1;
    }

    let use_cn = is_chinese && !trimmed.contains("and");
    Some(join_formatted_range_parts(&parts, use_cn))
}

fn same_sdt_container(sdt_contents: &[(ByteSpan, bool)], a: ByteSpan, b: ByteSpan) -> bool {
    sdt_contents.iter().all(|(sp, _)| {
        let a_in = sp.start <= a.start && a.end <= sp.end;
        let b_in = sp.start <= b.start && b.end <= sp.end;
        a_in == b_in
    })
}

fn collect_direct_ppr_sect_pr_spans(xml: &str) -> Vec<ByteSpan> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut spans = Vec::new();
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut sect_depth = 0usize;
    let mut sect_start = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let Ok(ev) = reader.read_event() else {
            break;
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth += 1,
                "w:txbxContent" if fallback_depth == 0 => txbx_depth += 1,
                "w:del" | "w:moveFrom" if fallback_depth == 0 && txbx_depth == 0 => del_depth += 1,
                "w:pPrChange" if fallback_depth == 0 && txbx_depth == 0 && del_depth == 0 => {
                    ppr_change_depth += 1;
                }
                _ if fallback_depth > 0
                    || txbx_depth > 0
                    || del_depth > 0
                    || ppr_change_depth > 0 => {}
                "w:p" => p_depth += 1,
                "w:pPr" if p_depth > 0 => ppr_depth += 1,
                "w:sectPr" if ppr_depth == 1 => {
                    if sect_depth == 0 {
                        sect_start = ev_start;
                    }
                    sect_depth += 1;
                }
                _ => {}
            },
            Event::Empty(ref e) => {
                if fallback_depth == 0
                    && txbx_depth == 0
                    && del_depth == 0
                    && ppr_change_depth == 0
                    && ppr_depth == 1
                    && sect_depth == 0
                    && e.name().as_ref() == "w:sectPr"
                {
                    spans.push(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                }
            }
            Event::End(ref e) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                "w:txbxContent" if fallback_depth == 0 => txbx_depth = txbx_depth.saturating_sub(1),
                "w:del" | "w:moveFrom" if fallback_depth == 0 && txbx_depth == 0 => {
                    del_depth = del_depth.saturating_sub(1);
                }
                "w:pPrChange" if fallback_depth == 0 && txbx_depth == 0 && del_depth == 0 => {
                    ppr_change_depth = ppr_change_depth.saturating_sub(1);
                }
                _ if fallback_depth > 0
                    || txbx_depth > 0
                    || del_depth > 0
                    || ppr_change_depth > 0 => {}
                "w:sectPr" if sect_depth > 0 => {
                    sect_depth -= 1;
                    if sect_depth == 0 {
                        spans.push(ByteSpan {
                            start: sect_start,
                            end: ev_end,
                        });
                    }
                }
                "w:pPr" => ppr_depth = ppr_depth.saturating_sub(1),
                "w:p" => p_depth = p_depth.saturating_sub(1),
                _ => {}
            },
            _ => {}
        }
    }
    spans
}

fn extract_direct_ppr_sect_prs(xml: &str) -> Vec<String> {
    if !xml.contains("w:sectPr") {
        return Vec::new();
    }
    collect_direct_ppr_sect_pr_spans(xml)
        .into_iter()
        .map(|sp| sp.slice(xml).to_string())
        .collect()
}

fn strip_direct_ppr_sect_prs(xml: &str) -> String {
    if !xml.contains("w:sectPr") {
        return xml.to_string();
    }
    let spans = collect_direct_ppr_sect_pr_spans(xml);
    if spans.is_empty() {
        return xml.to_string();
    }
    let mut patches = PatchSet::new();
    for sp in spans {
        patches.delete(sp);
    }
    patches.apply(xml).unwrap_or_else(|_| xml.to_string())
}

fn attach_sect_prs_to_block_tail(block_xml: &str, sect_prs: &[String]) -> String {
    if sect_prs.is_empty() {
        return block_xml.to_string();
    }
    let combined_sect = sect_prs.concat();
    let mut reader = Reader::from_str(block_xml);
    reader.config_mut().trim_text(false);
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut last_p_open_end: Option<usize> = None;
    let mut last_p_self_close: Option<(usize, usize)> = None;
    let mut last_ppr_close_start: Option<usize> = None;
    let mut last_ppr_self_close: Option<(usize, usize)> = None;
    let mut last_p_has_ppr = false;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let Ok(ev) = reader.read_event() else {
            break;
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth += 1,
                "w:txbxContent" if fallback_depth == 0 => txbx_depth += 1,
                _ if fallback_depth > 0 || txbx_depth > 0 => {}
                "w:p" => {
                    if p_depth == 0 {
                        last_p_open_end = Some(ev_end);
                        last_p_self_close = None;
                        last_ppr_close_start = None;
                        last_ppr_self_close = None;
                        last_p_has_ppr = false;
                    }
                    p_depth += 1;
                }
                "w:pPr" if p_depth == 1 => {
                    ppr_depth += 1;
                    last_p_has_ppr = true;
                }
                _ => {}
            },
            Event::Empty(ref e) => {
                if fallback_depth > 0 || txbx_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:p" if p_depth == 0 => {
                        last_p_open_end = None;
                        last_p_self_close = Some((ev_start, ev_end));
                        last_ppr_close_start = None;
                        last_ppr_self_close = None;
                        last_p_has_ppr = false;
                    }
                    "w:pPr" if p_depth == 1 && ppr_depth == 0 => {
                        last_p_has_ppr = true;
                        last_ppr_self_close = Some((ev_start, ev_end));
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                "w:txbxContent" if fallback_depth == 0 => txbx_depth = txbx_depth.saturating_sub(1),
                _ if fallback_depth > 0 || txbx_depth > 0 => {}
                "w:pPr" if p_depth == 1 && ppr_depth > 0 => {
                    ppr_depth -= 1;
                    if ppr_depth == 0 {
                        last_ppr_close_start = Some(ev_start);
                    }
                }
                "w:p" => p_depth = p_depth.saturating_sub(1),
                _ => {}
            },
            _ => {}
        }
    }

    if let Some(pos) = last_ppr_close_start {
        format!("{}{combined_sect}{}", &block_xml[..pos], &block_xml[pos..])
    } else if let Some((s, e)) = last_ppr_self_close {
        let open_end = e.saturating_sub(2);
        format!(
            "{}{}>{combined_sect}</w:pPr>{}",
            &block_xml[..s],
            &block_xml[s..open_end],
            &block_xml[e..]
        )
    } else if !last_p_has_ppr && let Some(pos) = last_p_open_end {
        format!(
            "{}<w:pPr>{combined_sect}</w:pPr>{}",
            &block_xml[..pos],
            &block_xml[pos..]
        )
    } else if let Some((s, e)) = last_p_self_close {
        let open_end = e.saturating_sub(2);
        format!(
            "{}{}<w:pPr>{combined_sect}</w:pPr></w:p>{}",
            &block_xml[..s],
            &block_xml[s..open_end],
            &block_xml[e..]
        )
    } else {
        format!("{block_xml}<w:p><w:pPr>{combined_sect}</w:pPr></w:p>")
    }
}

fn replace_first_number(display: &str, new_n: usize) -> String {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    if let Some(re) = RE.get_or_init(|| Regex::new(r"\d+").ok()).as_ref()
        && let Some(m) = re.find(display)
    {
        format!("{}{new_n}{}", &display[..m.start()], &display[m.end()..])
    } else {
        new_n.to_string()
    }
}

fn format_label_for_display_change(
    old_display: &str,
    new_lbl: &LabelKey,
    mode: NumberingMode,
) -> String {
    if mode == NumberingMode::Chapter && new_lbl.chapter.is_some() {
        static CH_RE: OnceLock<Option<Regex>> = OnceLock::new();
        if let Some(ch_re) = CH_RE
            .get_or_init(|| {
                Regex::new(r"([A-Za-z]+|\d+)([-–\u{2010}\u{2011}\u{2212}\.])(\d+)").ok()
            })
            .as_ref()
            && let Some(m) = ch_re.find(old_display)
            && let Some(caps) = ch_re.captures(m.as_str())
        {
            let orig_sep = caps
                .get(2)
                .and_then(|s| s.as_str().chars().next())
                .unwrap_or('-');
            let rep = new_lbl.format_with_sep(Some(orig_sep));
            return format!(
                "{}{rep}{}",
                &old_display[..m.start()],
                &old_display[m.end()..]
            );
        }
    }
    replace_first_number(old_display, new_lbl.seq)
}

// ---------------------------------------------------------------------------
// Figure cross-reference engine
// ---------------------------------------------------------------------------

fn build_figure_caption_regex(custom_label: Option<&str>) -> Result<CachedRegex, ReviewError> {
    let Some(label) = custom_label else {
        static RE: OnceLock<Option<Regex>> = OnceLock::new();
        let re = RE
            .get_or_init(|| {
                Regex::new(
                    r"^((?i:Extended\s+Data\s+|ED\s+|Supplementary\s+|Supp\.?\s+|SI\s+)|扩展数据\s*|拓展数据\s*|补充\s*|附)?((?i:Figures?|Figs?\.?)|图)\s*([Ss])?((?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+|\d+)",
                )
                .ok()
            })
            .as_ref()
            .ok_or_else(|| ReviewError::Edit("failed to compile figure caption regex".into()))?;
        return Ok(CachedRegex::Static(re));
    };
    let core = custom_core_regex_fragment(label);
    let pat = format!(
        r"^((?i:Extended\s+Data\s+|ED\s+|Supplementary\s+|Supp\.?\s+|SI\s+)|扩展数据\s*|拓展数据\s*|补充\s*|附)?({core})\s*([Ss])?((?:[A-Za-z]+|\d+)[-–\u{{2010}}\u{{2011}}\u{{2212}}\.]\d+|\d+)"
    );
    Regex::new(&pat)
        .map(CachedRegex::Owned)
        .map_err(|e| ReviewError::Edit(e.to_string()))
}

fn compile_figure_prose_regex(core: &str, chapter_mode: bool) -> Result<Regex, ReviewError> {
    let num_pat = if chapter_mode {
        let single_ch = r"[Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+(?:\s*[\(（][a-zA-Z]+(?:[–—-][a-zA-Z]+)?[\)）]|[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?";
        format!(
            r"(?:{single_ch})(?:\s*(?:[–~～,、，]|-|至|到|\bto\b|\band\b|和|与|及|&)\s*(?:(?i:and)\s+|和\s*)?(?:{single_ch}))*"
        )
    } else {
        let single_fl =
            r"[Ss]?\d+(?:\s*[\(（][a-zA-Z]+(?:[–—-][a-zA-Z]+)?[\)）]|[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?";
        format!(
            r"(?:{single_fl})(?:\s*(?:[–~～,、，]|-|至|到|\bto\b|\band\b|和|与|及|&)\s*(?:(?i:and)\s+|和\s*)?(?:{single_fl}))*"
        )
    };
    let pat = format!(
        r"((?i:Extended\s+Data\s+|ED\s+|Supplementary\s+|Supp\.?\s+|SI\s+)|扩展数据\s*|拓展数据\s*|补充\s*|附)?({core})(\s*)({num_pat})"
    );
    Regex::new(&pat).map_err(|e| ReviewError::Edit(e.to_string()))
}

fn build_figure_prose_regex(
    custom_label: Option<&str>,
    chapter_mode: bool,
) -> Result<CachedRegex, ReviewError> {
    let Some(label) = custom_label else {
        static CH_RE: OnceLock<Option<Regex>> = OnceLock::new();
        static FL_RE: OnceLock<Option<Regex>> = OnceLock::new();
        let slot = if chapter_mode { &CH_RE } else { &FL_RE };
        let re = slot
            .get_or_init(|| {
                compile_figure_prose_regex(r"(?i:Figures?|Figs?\.?)|图", chapter_mode).ok()
            })
            .as_ref()
            .ok_or_else(|| ReviewError::Edit("failed to compile figure prose regex".into()))?;
        return Ok(CachedRegex::Static(re));
    };
    let core = custom_core_regex_fragment(label);
    compile_figure_prose_regex(&core, chapter_mode).map(CachedRegex::Owned)
}

fn compile_figure_single_link_regex(core: &str, chapter_mode: bool) -> Result<Regex, ReviewError> {
    let id_pat = if chapter_mode {
        r"([Ss]?)((?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+)"
    } else {
        r"([Ss]?)(\d+)"
    };
    let pat = format!(
        r"((?i:Extended\s+Data\s+|ED\s+|Supplementary\s+|Supp\.?\s+|SI\s+)|扩展数据\s*|拓展数据\s*|补充\s*|附)?({core})(\s*){id_pat}"
    );
    Regex::new(&pat).map_err(|e| ReviewError::Edit(e.to_string()))
}

fn build_figure_single_link_regex(
    custom_label: Option<&str>,
    chapter_mode: bool,
) -> Result<CachedRegex, ReviewError> {
    let Some(label) = custom_label else {
        static CH_RE: OnceLock<Option<Regex>> = OnceLock::new();
        static FL_RE: OnceLock<Option<Regex>> = OnceLock::new();
        let slot = if chapter_mode { &CH_RE } else { &FL_RE };
        let re = slot
            .get_or_init(|| {
                compile_figure_single_link_regex(r"(?i:Figures?|Figs?\.?)|图", chapter_mode).ok()
            })
            .as_ref()
            .ok_or_else(|| ReviewError::Edit("failed to compile figure link regex".into()))?;
        return Ok(CachedRegex::Static(re));
    };
    let core = custom_core_regex_fragment(label);
    compile_figure_single_link_regex(&core, chapter_mode).map(CachedRegex::Owned)
}

fn parse_figure_caption_key(
    cap_re: &Regex,
    trimmed: &str,
) -> Option<(String, String, String, LabelKey, usize)> {
    let caps = cap_re.captures(trimmed)?;
    let extra_prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_string();
    let core_word = caps.get(2)?.as_str().to_string();
    let s_prefix = caps.get(3).map(|m| m.as_str()).unwrap_or("").to_string();
    let raw_m = caps.get(4)?;
    let key = LabelKey::parse(raw_m.as_str()).ok()?;
    let end_offset = raw_m.end();
    Some((extra_prefix, core_word, s_prefix, key, end_offset))
}

/// Detects caption paragraphs (and adjacent drawing paragraphs + bilingual paired captions)
/// matching `scope` and `opts` in document order using two-pass drawing claiming so strong
/// captions always win adjacent drawings before fallback candidates.
pub fn detect_figure_blocks_with_opts(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: FigureScope,
    opts: &XrefOptions,
) -> Result<Vec<FigureBlock>, ReviewError> {
    let ctx = XrefScanContext::new(doc_xml, index, true)?;
    detect_figure_blocks_with_ctx(doc_xml, index, scope, opts, &ctx)
}

fn detect_figure_blocks_with_ctx(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: FigureScope,
    opts: &XrefOptions,
    ctx: &XrefScanContext,
) -> Result<Vec<FigureBlock>, ReviewError> {
    let cap_re = build_figure_caption_regex(opts.custom_label.as_deref())?;
    let sdt_contents = ctx.sdt_contents();

    struct FigCandidate {
        p_idx: usize,
        key: LabelKey,
        is_chinese: bool,
        is_strong: bool,
        starts_prose_verb: bool,
        seq_field_idx: Option<usize>,
    }

    let starts_en_prose_verb = |tail: &str| -> bool {
        let lower = tail.trim_start().to_ascii_lowercase();
        [
            "shows ",
            "illustrates ",
            "presents ",
            "displays ",
            "summarizes ",
            "compares ",
            "gives ",
            "indicates ",
            "demonstrates ",
            "reveals ",
            "depicts ",
            "lists ",
            "is ",
            "are ",
            "was ",
            "were ",
            "can ",
            "may ",
            "suggests ",
            "highlights ",
        ]
        .iter()
        .any(|v| lower.starts_with(v))
    };

    let mut candidates = Vec::new();
    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        if para.in_table
            || para.in_textbox
            || ctx.para_starts_with_protected_or_xref_field(doc_xml, index, p_idx)
        {
            continue;
        }
        let trimmed = para.final_text.trim();
        let Some((extra_prefix, core_word, s_prefix, key, after_off)) =
            parse_figure_caption_key(&cap_re, trimmed)
        else {
            continue;
        };
        if scope_of_fig_prefix(&extra_prefix, &s_prefix) != scope {
            continue;
        }
        let after_num = &trimmed[after_off..];
        let is_chinese = is_cjk_prefix_char(&core_word) || is_cjk_prefix_char(&extra_prefix);
        let seq_field = ctx.find_seq_field_in_para(index, p_idx, |id| {
            id.eq_ignore_ascii_case(scope.seq_identifier())
        });
        let is_strong = is_caption_tail_valid(after_num, is_chinese, seq_field.is_some(), false);
        let starts_prose_verb = if is_chinese {
            starts_with_cjk_body_verb(after_num)
        } else {
            starts_en_prose_verb(after_num)
        };
        candidates.push(FigCandidate {
            p_idx,
            key,
            is_chinese,
            is_strong,
            starts_prose_verb,
            seq_field_idx: seq_field.map(|f| f.index),
        });
    }

    let next_after_para = |p_idx: usize| -> usize {
        let p_span = index.paragraphs[p_idx].span;
        let mut next = p_idx + 1;
        while next < index.paragraphs.len()
            && index.paragraphs[next].in_textbox
            && index.paragraphs[next].span.start >= p_span.start
            && index.paragraphs[next].span.end <= p_span.end
        {
            next += 1;
        }
        next
    };

    let find_drawing = |p_idx: usize, claimed_d: &HashSet<usize>, claimed_c: &HashSet<usize>| {
        let cap_span = index.paragraphs[p_idx].span;
        if let Some(dp) = (0..p_idx).rev().find(|&i| !index.paragraphs[i].in_textbox) {
            let dp_span = index.paragraphs[dp].span;
            let skipped_only_inside_dp = ((dp + 1)..p_idx).all(|i| {
                index.paragraphs[i].in_textbox
                    && index.paragraphs[i].span.start >= dp_span.start
                    && index.paragraphs[i].span.end <= dp_span.end
            });
            if skipped_only_inside_dp
                && !claimed_d.contains(&dp)
                && !claimed_c.contains(&dp)
                && index.paragraphs[dp].has_drawings
                && index.paragraphs[dp].final_text.trim().is_empty()
                && !index.paragraphs[dp].in_table
                && !index.paragraphs[dp].in_textbox
                && !index
                    .tables
                    .iter()
                    .any(|t| t.span.start >= dp_span.end && t.span.end <= cap_span.start)
                && same_sdt_container(sdt_contents, cap_span, dp_span)
            {
                return Some(dp);
            }
        }
        let next = next_after_para(p_idx);
        if next < index.paragraphs.len()
            && !claimed_d.contains(&next)
            && !claimed_c.contains(&next)
            && index.paragraphs[next].has_drawings
            && index.paragraphs[next].final_text.trim().is_empty()
            && !index.paragraphs[next].in_table
            && !index.paragraphs[next].in_textbox
            && !index.tables.iter().any(|t| {
                t.span.start >= cap_span.end && t.span.end <= index.paragraphs[next].span.start
            })
            && same_sdt_container(sdt_contents, cap_span, index.paragraphs[next].span)
        {
            return Some(next);
        }
        None
    };

    let mut claimed_drawing_paras: HashSet<usize> = HashSet::new();
    let mut claimed_caption_paras: HashSet<usize> = HashSet::new();
    let mut resolved_map: HashMap<usize, (Option<usize>, Option<usize>)> = HashMap::new();

    // Pass 1: strong captions claim adjacent drawings and bilingual companions first
    for c in candidates.iter().filter(|c| c.is_strong) {
        if claimed_caption_paras.contains(&c.p_idx) {
            continue;
        }
        let drawing_para = find_drawing(c.p_idx, &claimed_drawing_paras, &claimed_caption_paras);
        let mut secondary_caption_para = None;
        let next_p = next_after_para(c.p_idx);
        if next_p < index.paragraphs.len()
            && !claimed_drawing_paras.contains(&next_p)
            && !index.paragraphs[next_p].has_drawings
            && !index.paragraphs[next_p].in_table
            && !index.paragraphs[next_p].in_textbox
            && same_sdt_container(
                sdt_contents,
                index.paragraphs[c.p_idx].span,
                index.paragraphs[next_p].span,
            )
        {
            let next_trimmed = index.paragraphs[next_p].final_text.trim();
            if let Some((n_extra, n_core, n_s, n_key, n_after)) =
                parse_figure_caption_key(&cap_re, next_trimmed)
            {
                let next_is_cn = is_cjk_prefix_char(&n_core) || is_cjk_prefix_char(&n_extra);
                if scope_of_fig_prefix(&n_extra, &n_s) == scope
                    && n_key.norm_key() == c.key.norm_key()
                    && next_is_cn != c.is_chinese
                    && is_caption_tail_valid(&next_trimmed[n_after..], next_is_cn, false, true)
                {
                    secondary_caption_para = Some(next_p);
                    claimed_caption_paras.insert(next_p);
                }
            }
        }
        if let Some(dp) = drawing_para {
            claimed_drawing_paras.insert(dp);
        }
        claimed_caption_paras.insert(c.p_idx);
        resolved_map.insert(c.p_idx, (drawing_para, secondary_caption_para));
    }

    // Pass 2: weak captions (no punctuation) only match if paired with an unclaimed drawing and NOT prose verbs
    for c in candidates
        .iter()
        .filter(|c| !c.is_strong && !c.starts_prose_verb)
    {
        if claimed_caption_paras.contains(&c.p_idx) {
            continue;
        }
        if let Some(dp) = find_drawing(c.p_idx, &claimed_drawing_paras, &claimed_caption_paras) {
            claimed_drawing_paras.insert(dp);
            claimed_caption_paras.insert(c.p_idx);
            resolved_map.insert(c.p_idx, (Some(dp), None));
        }
    }

    let mut blocks = Vec::new();
    for c in &candidates {
        let Some(&(drawing_para, secondary_caption_para)) = resolved_map.get(&c.p_idx) else {
            continue;
        };
        let para = &index.paragraphs[c.p_idx];
        let mut span = para.span;
        if let Some(dp) = drawing_para {
            let d_span = index.paragraphs[dp].span;
            span.start = span.start.min(d_span.start);
            span.end = span.end.max(d_span.end);
        }
        if let Some(sp) = secondary_caption_para {
            let s_span = index.paragraphs[sp].span;
            span.start = span.start.min(s_span.start);
            span.end = span.end.max(s_span.end);
        }

        let bookmark_name = index
            .bookmarks
            .iter()
            .find(|b| b.para_idx == Some(c.p_idx) && !b.name.starts_with("_GoBack"))
            .map(|b| b.name.clone());

        blocks.push(FigureBlock {
            number: c.key.seq,
            label: c.key.canonical_id(),
            drawing_para,
            caption_para: c.p_idx,
            secondary_caption_para,
            span,
            bookmark_name,
            seq_field_idx: c.seq_field_idx,
        });
    }

    Ok(blocks)
}

/// Backward-compatible figure block detector using `XrefOptions::default()`.
pub fn detect_figure_blocks(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: FigureScope,
) -> Result<Vec<FigureBlock>, ReviewError> {
    detect_figure_blocks_with_opts(doc_xml, index, scope, &XrefOptions::default())
}

/// Automatically computes `old_label -> new_label` (per chapter in Chapter mode, or `1..=N` in Flat mode)
/// and performs a single-pass collision-free rewrite across captions, prose mentions, and native `SEQ`/`REF` fields.
pub fn sync_figures_auto_with_opts(
    doc_xml: &str,
    scope: FigureScope,
    opts: &EditOptions,
    xref_opts: &XrefOptions,
) -> Result<(String, FigureSyncReport), ReviewError> {
    let (xml, outcome) =
        sync_caption_domain_auto_with_opts(doc_xml, CaptionDomain::figure(scope), opts, xref_opts)?;
    Ok((xml, outcome.into_figure_report(scope)))
}

/// Backward-compatible wrapper using `XrefOptions::default()`.
pub fn sync_figures_auto(
    doc_xml: &str,
    scope: FigureScope,
    opts: &EditOptions,
) -> Result<(String, FigureSyncReport), ReviewError> {
    sync_figures_auto_with_opts(doc_xml, scope, opts, &XrefOptions::default())
}

fn resolve_label_selector(
    raw: &str,
    chapter_ctx: Option<&str>,
    available: &[(LabelKey, ByteSpan)],
) -> Result<LabelKey, ReviewError> {
    let parsed = LabelKey::parse(raw)?;
    if parsed.chapter.is_none()
        && let Some(ch) = chapter_ctx
    {
        let candidate = LabelKey::chaptered(ch, '-', parsed.seq);
        if available
            .iter()
            .any(|(k, _)| k.norm_key() == candidate.norm_key())
        {
            return Ok(candidate);
        }
    }
    Ok(parsed)
}

fn apply_block_reorder_by_label(
    doc_xml: &str,
    kind_label: &str,
    items: &[(LabelKey, ByteSpan)],
    new_order: Option<&[String]>,
    delete_labels: &[String],
    chapter_ctx: Option<&str>,
) -> Result<(String, Vec<usize>, Vec<String>, Vec<usize>, Vec<String>), ReviewError> {
    let physical_before_nums: Vec<usize> = items.iter().map(|(k, _)| k.seq).collect();
    let physical_before_labels: Vec<String> = items.iter().map(|(k, _)| k.canonical_id()).collect();
    let mut block_map: HashMap<(Option<String>, usize), Vec<ByteSpan>> = HashMap::new();
    for (k, sp) in items {
        block_map.entry(k.norm_key()).or_default().push(*sp);
    }

    let mut del_keys = Vec::with_capacity(delete_labels.len());
    let mut del_nums = Vec::with_capacity(delete_labels.len());
    let mut del_norm_labels = Vec::with_capacity(delete_labels.len());
    let mut delete_set: HashSet<(Option<String>, usize)> = HashSet::new();

    for raw in delete_labels {
        let key = resolve_label_selector(raw, chapter_ctx, items)?;
        let nk = key.norm_key();
        if !block_map.contains_key(&nk) {
            return Err(ReviewError::Edit(format!(
                "cannot delete {kind_label} '{}': not found among detected {kind_label}s ({physical_before_labels:?})",
                raw
            )));
        }
        del_nums.push(key.seq);
        del_norm_labels.push(key.canonical_id());
        if delete_set.insert(nk) {
            del_keys.push(key);
        }
    }

    let surviving_all: Vec<(LabelKey, ByteSpan)> = items
        .iter()
        .filter(|(k, _)| !delete_set.contains(&k.norm_key()))
        .cloned()
        .collect();

    let mut patches = PatchSet::new();
    for k in &del_keys {
        for &sp in &block_map[&k.norm_key()] {
            let sect_prs = extract_direct_ppr_sect_prs(sp.slice(doc_xml));
            if sect_prs.is_empty() {
                patches.delete(sp);
            } else {
                let kept_breaks: String = sect_prs
                    .into_iter()
                    .map(|s| format!("<w:p><w:pPr>{s}</w:pPr></w:p>"))
                    .collect();
                patches.replace(sp, kept_breaks);
            }
        }
    }

    if let Some(ord) = new_order {
        let ch_filter = chapter_ctx.map(|c| c.to_ascii_uppercase());
        let target_slots: Vec<(LabelKey, ByteSpan)> = if let Some(ref ch_up) = ch_filter {
            surviving_all
                .iter()
                .filter(|(k, _)| {
                    k.chapter.as_deref().map(str::to_ascii_uppercase).as_deref()
                        == Some(ch_up.as_str())
                })
                .cloned()
                .collect()
        } else {
            surviving_all.clone()
        };

        let mut slot_counts: HashMap<(Option<String>, usize), usize> = HashMap::new();
        for (k, _) in &target_slots {
            let nk = k.norm_key();
            let c = slot_counts.entry(nk).or_insert(0);
            *c += 1;
            if *c > 1 {
                return Err(ReviewError::Edit(format!(
                    "duplicate {kind_label} '{}' in document; cannot unambiguously reorder by label",
                    k.canonical_id()
                )));
            }
        }
        let slot_set: HashSet<(Option<String>, usize)> = slot_counts.into_keys().collect();

        let mut desired: Vec<LabelKey> = Vec::with_capacity(ord.len());
        let mut seen: HashSet<(Option<String>, usize)> = HashSet::new();
        for raw in ord {
            let key = resolve_label_selector(raw, chapter_ctx, items)?;
            let nk = key.norm_key();
            if !slot_set.contains(&nk) {
                return Err(ReviewError::Edit(format!(
                    "{kind_label} '{}' in --order is missing, in another chapter, or listed in --delete",
                    raw
                )));
            }
            if !seen.insert(nk) {
                return Err(ReviewError::Edit(format!(
                    "duplicate {kind_label} '{}' in --order",
                    raw
                )));
            }
            desired.push(key);
        }
        if desired.len() != target_slots.len() {
            let missing: Vec<String> = target_slots
                .iter()
                .filter(|(k, _)| !seen.contains(&k.norm_key()))
                .map(|(k, _)| k.canonical_id())
                .collect();
            return Err(ReviewError::Edit(format!(
                "--order must specify all surviving {kind_label}s in scope/chapter (missing {missing:?})"
            )));
        }

        for ((slot_key, slot_span), target_key) in target_slots.iter().zip(desired.iter()) {
            if slot_key.norm_key() != target_key.norm_key() {
                let Some(src_span) = block_map[&target_key.norm_key()].first().copied() else {
                    continue;
                };
                let slot_sects = extract_direct_ppr_sect_prs(slot_span.slice(doc_xml));
                let clean_src = strip_direct_ppr_sect_prs(src_span.slice(doc_xml));
                let final_src = attach_sect_prs_to_block_tail(&clean_src, &slot_sects);
                patches.replace(*slot_span, final_src);
            }
        }
    }

    let reordered_xml = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };

    Ok((
        reordered_xml,
        del_nums,
        del_norm_labels,
        physical_before_nums,
        physical_before_labels,
    ))
}

/// Physically deletes and/or reorders figure blocks by label (`"4"`, `"1-2"`, `"S1"`, etc.)
/// and automatically syncs all captions, prose mentions, and native `SEQ`/`REF` fields.
pub fn reorder_figures_by_label(
    doc_xml: &str,
    scope: FigureScope,
    new_order: Option<&[String]>,
    delete_labels: &[String],
    opts: &EditOptions,
    xref_opts: &XrefOptions,
) -> Result<(String, FigureReorderReport), ReviewError> {
    let (xml, outcome) = reorder_caption_domain_by_label(
        doc_xml,
        CaptionDomain::figure(scope),
        new_order,
        delete_labels,
        opts,
        xref_opts,
    )?;
    Ok((xml, outcome.into_figure_report(scope)))
}

/// Backward-compatible wrapper taking numeric IDs.
pub fn reorder_figures(
    doc_xml: &str,
    scope: FigureScope,
    new_order: Option<&[usize]>,
    delete_nums: &[usize],
    opts: &EditOptions,
) -> Result<(String, FigureReorderReport), ReviewError> {
    let ord_strings: Option<Vec<String>> =
        new_order.map(|s| s.iter().map(ToString::to_string).collect());
    let del_strings: Vec<String> = delete_nums.iter().map(ToString::to_string).collect();
    reorder_figures_by_label(
        doc_xml,
        scope,
        ord_strings.as_deref(),
        &del_strings,
        opts,
        &XrefOptions::default(),
    )
}

/// Upgrades plain-text figure captions (`Fig. N`, `图1-2`, `Fig. S1`) into Word native bookmarks + `SEQ` fields,
/// and upgrades single prose references (including `Fig. 1a` -> `[REF ...]a`, `图1-2(a)` -> `[REF ...](a)`)
/// into clickable `REF _RefWordxFig... \h` fields.
pub fn link_figure_xrefs_with_opts(
    doc_xml: &str,
    scope: FigureScope,
    xref_opts: &XrefOptions,
) -> Result<(String, LinkXrefReport), ReviewError> {
    let (xml, outcome) =
        link_caption_domain_xrefs_with_opts(doc_xml, CaptionDomain::figure(scope), xref_opts)?;
    Ok((xml, outcome.into_figure_report(scope)))
}

/// Backward-compatible wrapper using `XrefOptions::default()`.
pub fn link_figure_xrefs(
    doc_xml: &str,
    scope: FigureScope,
) -> Result<(String, LinkXrefReport), ReviewError> {
    link_figure_xrefs_with_opts(doc_xml, scope, &XrefOptions::default())
}

fn is_single_xref_expr(expr: &str, strip_supp_prefix: bool) -> bool {
    let candidate = if strip_supp_prefix {
        expr.strip_prefix(['S', 's']).unwrap_or(expr)
    } else {
        expr
    };
    (!strip_supp_prefix || !candidate.is_empty())
        && !candidate.contains(['–', '至', '~', ',', '、', '和'])
        && !candidate.contains(" and ")
}

fn adjust_fig_word_plurality(word: &str, new_expr: &str) -> String {
    if is_single_xref_expr(new_expr, true) {
        match word {
            "Figs." => "Fig.".to_string(),
            "Figs" => "Fig".to_string(),
            "Figures" => "Figure".to_string(),
            "figs." => "fig.".to_string(),
            "figs" => "fig".to_string(),
            "figures" => "figure".to_string(),
            _ => word.to_string(),
        }
    } else {
        word.to_string()
    }
}

// ---------------------------------------------------------------------------
// Table cross-reference engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableScope {
    Main,
    ExtendedData,
    Supplementary,
}

impl TableScope {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "main" | "" => Ok(Self::Main),
            "extended" | "extended_data" | "extended-data" | "ed" => Ok(Self::ExtendedData),
            "supplementary" | "supp" | "s" => Ok(Self::Supplementary),
            other => Err(ReviewError::Edit(format!(
                "unknown table scope '{other}' (expected main|extended_data|supplementary)"
            ))),
        }
    }

    fn seq_identifier(self) -> &'static str {
        match self {
            TableScope::Main => "Table",
            TableScope::ExtendedData => "ExtendedDataTable",
            TableScope::Supplementary => "SupplementaryTable",
        }
    }

    fn bookmark_name(self, key: &LabelKey) -> String {
        let suffix = key.bookmark_suffix();
        match self {
            TableScope::Main => format!("_RefWordxTbl{suffix}"),
            TableScope::ExtendedData => format!("_RefWordxEDTbl{suffix}"),
            TableScope::Supplementary => format!("_RefWordxSuppTbl{suffix}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableBlock {
    pub number: usize,
    #[serde(default)]
    pub label: String,
    pub table_idx: Option<usize>,
    pub caption_para: usize,
    #[serde(default)]
    pub secondary_caption_para: Option<usize>,
    pub span: ByteSpan,
    pub bookmark_name: Option<String>,
    pub seq_field_idx: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableSyncReport {
    pub scope: TableScope,
    #[serde(default)]
    pub numbering_mode: String,
    pub tables_detected: usize,
    pub number_mapping: Vec<(usize, usize)>,
    #[serde(default)]
    pub label_mapping: Vec<(String, String)>,
    pub replacements: usize,
    pub paragraphs_modified: usize,
    pub changes: Vec<RenumberEdit>,
    pub dangling_refs: Vec<DanglingRef>,
    pub native_xrefs_updated: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableReorderReport {
    pub scope: TableScope,
    pub deleted: Vec<usize>,
    #[serde(default)]
    pub deleted_labels: Vec<String>,
    pub physical_order_before: Vec<usize>,
    #[serde(default)]
    pub physical_labels_before: Vec<String>,
    pub sync: TableSyncReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkTableXrefReport {
    pub scope: TableScope,
    pub captions_linked: usize,
    pub prose_refs_linked: usize,
    pub bookmarks_created: Vec<String>,
}

fn build_table_caption_regex(custom_label: Option<&str>) -> Result<CachedRegex, ReviewError> {
    let Some(label) = custom_label else {
        static RE: OnceLock<Option<Regex>> = OnceLock::new();
        let re = RE
            .get_or_init(|| {
                Regex::new(
                    r"^((?i:Extended\s+Data\s+|ED\s+|Supplementary\s+|Supp\.?\s+|SI\s+)|扩展数据\s*|拓展数据\s*|补充\s*|附)?((?i:Tables?|Tabs?\.?)|表)\s*([Ss])?((?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+|\d+)",
                )
                .ok()
            })
            .as_ref()
            .ok_or_else(|| ReviewError::Edit("failed to compile table caption regex".into()))?;
        return Ok(CachedRegex::Static(re));
    };
    let core = custom_core_regex_fragment(label);
    let pat = format!(
        r"^((?i:Extended\s+Data\s+|ED\s+|Supplementary\s+|Supp\.?\s+|SI\s+)|扩展数据\s*|拓展数据\s*|补充\s*|附)?({core})\s*([Ss])?((?:[A-Za-z]+|\d+)[-–\u{{2010}}\u{{2011}}\u{{2212}}\.]\d+|\d+)"
    );
    Regex::new(&pat)
        .map(CachedRegex::Owned)
        .map_err(|e| ReviewError::Edit(e.to_string()))
}

fn build_table_prose_regex(
    custom_label: Option<&str>,
    chapter_mode: bool,
) -> Result<CachedRegex, ReviewError> {
    let Some(label) = custom_label else {
        static CH_RE: OnceLock<Option<Regex>> = OnceLock::new();
        static FL_RE: OnceLock<Option<Regex>> = OnceLock::new();
        let slot = if chapter_mode { &CH_RE } else { &FL_RE };
        let re = slot
            .get_or_init(|| {
                compile_figure_prose_regex(r"(?i:Tables?|Tabs?\.?)|表", chapter_mode).ok()
            })
            .as_ref()
            .ok_or_else(|| ReviewError::Edit("failed to compile table prose regex".into()))?;
        return Ok(CachedRegex::Static(re));
    };
    let core = custom_core_regex_fragment(label);
    compile_figure_prose_regex(&core, chapter_mode).map(CachedRegex::Owned)
}

fn build_table_single_link_regex(
    custom_label: Option<&str>,
    chapter_mode: bool,
) -> Result<CachedRegex, ReviewError> {
    let Some(label) = custom_label else {
        static CH_RE: OnceLock<Option<Regex>> = OnceLock::new();
        static FL_RE: OnceLock<Option<Regex>> = OnceLock::new();
        let slot = if chapter_mode { &CH_RE } else { &FL_RE };
        let re = slot
            .get_or_init(|| {
                compile_figure_single_link_regex(r"(?i:Tables?|Tabs?\.?)|表", chapter_mode).ok()
            })
            .as_ref()
            .ok_or_else(|| ReviewError::Edit("failed to compile table link regex".into()))?;
        return Ok(CachedRegex::Static(re));
    };
    let core = custom_core_regex_fragment(label);
    compile_figure_single_link_regex(&core, chapter_mode).map(CachedRegex::Owned)
}

/// Detects table caption paragraphs (and adjacent `<w:tbl>` blocks + bilingual pairs).
pub fn detect_table_blocks_with_opts(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: TableScope,
    opts: &XrefOptions,
) -> Result<Vec<TableBlock>, ReviewError> {
    let ctx = XrefScanContext::new(doc_xml, index, true)?;
    detect_table_blocks_with_ctx(doc_xml, index, scope, opts, &ctx)
}

fn detect_table_blocks_with_ctx(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: TableScope,
    opts: &XrefOptions,
    ctx: &XrefScanContext,
) -> Result<Vec<TableBlock>, ReviewError> {
    let cap_re = build_table_caption_regex(opts.custom_label.as_deref())?;
    let sdt_contents = ctx.sdt_contents();

    struct Candidate {
        p_idx: usize,
        key: LabelKey,
        is_chinese: bool,
        has_cap_punct: bool,
        seq_field_idx: Option<usize>,
    }

    let mut candidates = Vec::new();
    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        if para.in_table
            || para.in_textbox
            || ctx.para_starts_with_protected_or_xref_field(doc_xml, index, p_idx)
        {
            continue;
        }
        let trimmed = para.final_text.trim();
        let Some((extra, core, s_prefix, key, after_off)) =
            parse_figure_caption_key(&cap_re, trimmed)
        else {
            continue;
        };
        if scope_of_table_prefix(&extra, &s_prefix) != scope {
            continue;
        }
        let is_chinese = is_cjk_prefix_char(&core) || is_cjk_prefix_char(&extra);
        let after_num = &trimmed[after_off..];
        let seq_field = ctx.find_seq_field_in_para(index, p_idx, |id| {
            id.eq_ignore_ascii_case(scope.seq_identifier())
        });
        let has_cap_punct =
            is_caption_tail_valid(after_num, is_chinese, seq_field.is_some(), false);
        candidates.push(Candidate {
            p_idx,
            key,
            is_chinese,
            has_cap_punct,
            seq_field_idx: seq_field.map(|f| f.index),
        });
    }

    // Pass 1: strong captions claim adjacent tables first; then weak candidates
    let mut claimed_tables: HashSet<usize> = HashSet::new();
    let mut claimed_paras: HashSet<usize> = HashSet::new();
    let mut strong_table_map: HashMap<usize, Option<usize>> = HashMap::new();
    let mut paired_map: HashMap<usize, Option<usize>> = HashMap::new();

    for c in candidates
        .iter()
        .filter(|c| c.has_cap_punct || c.seq_field_idx.is_some())
    {
        if claimed_paras.contains(&c.p_idx) {
            continue;
        }
        let mut search_span = index.paragraphs[c.p_idx].span;
        let mut sec_para = None;
        if c.p_idx + 1 < index.paragraphs.len()
            && !index.paragraphs[c.p_idx + 1].in_table
            && !index.paragraphs[c.p_idx + 1].in_textbox
            && same_sdt_container(
                sdt_contents,
                index.paragraphs[c.p_idx].span,
                index.paragraphs[c.p_idx + 1].span,
            )
        {
            let next_trimmed = index.paragraphs[c.p_idx + 1].final_text.trim();
            if let Some((n_ext, n_core, n_s, n_key, n_after)) =
                parse_figure_caption_key(&cap_re, next_trimmed)
            {
                let next_cn = is_cjk_prefix_char(&n_core) || is_cjk_prefix_char(&n_ext);
                if scope_of_table_prefix(&n_ext, &n_s) == scope
                    && n_key.norm_key() == c.key.norm_key()
                    && next_cn != c.is_chinese
                    && is_caption_tail_valid(&next_trimmed[n_after..], next_cn, false, true)
                {
                    sec_para = Some(c.p_idx + 1);
                    claimed_paras.insert(c.p_idx + 1);
                    search_span.end = search_span.end.max(index.paragraphs[c.p_idx + 1].span.end);
                }
            }
        }
        claimed_paras.insert(c.p_idx);
        let tbl_idx = ctx.find_adjacent_unclaimed_table(search_span, &claimed_tables);
        if let Some(ti) = tbl_idx {
            claimed_tables.insert(ti);
        }
        strong_table_map.insert(c.p_idx, tbl_idx);
        paired_map.insert(c.p_idx, sec_para);
    }

    let mut assigned: Vec<(usize, Option<usize>, Option<usize>)> = Vec::new();
    for c in &candidates {
        if let Some(&tbl_idx) = strong_table_map.get(&c.p_idx) {
            assigned.push((
                c.p_idx,
                tbl_idx,
                paired_map.get(&c.p_idx).copied().flatten(),
            ));
        } else if !claimed_paras.contains(&c.p_idx) {
            let tbl_idx =
                ctx.find_adjacent_unclaimed_table(index.paragraphs[c.p_idx].span, &claimed_tables);
            if let Some(ti) = tbl_idx {
                claimed_tables.insert(ti);
                assigned.push((c.p_idx, Some(ti), None));
            }
        }
    }

    let mut blocks = Vec::new();
    for (p_idx, table_idx, sec_para) in assigned {
        let Some(c) = candidates.iter().find(|x| x.p_idx == p_idx) else {
            continue;
        };
        let para = &index.paragraphs[p_idx];
        let mut span = para.span;
        if let Some(sp) = sec_para {
            span.end = span.end.max(index.paragraphs[sp].span.end);
        }
        if let Some(ti) = table_idx {
            let t_span = index.tables[ti].span;
            span.start = span.start.min(t_span.start);
            span.end = span.end.max(t_span.end);
        }
        let bookmark_name = index
            .bookmarks
            .iter()
            .find(|b| b.para_idx == Some(p_idx) && !b.name.starts_with("_GoBack"))
            .map(|b| b.name.clone());

        blocks.push(TableBlock {
            number: c.key.seq,
            label: c.key.canonical_id(),
            table_idx,
            caption_para: p_idx,
            secondary_caption_para: sec_para,
            span,
            bookmark_name,
            seq_field_idx: c.seq_field_idx,
        });
    }

    Ok(blocks)
}

/// Backward-compatible table block detector.
pub fn detect_table_blocks(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: TableScope,
) -> Result<Vec<TableBlock>, ReviewError> {
    detect_table_blocks_with_opts(doc_xml, index, scope, &XrefOptions::default())
}

/// Syncs table captions, prose mentions (English & Chinese, flat & chapter-numbered), and native `SEQ`/`REF` fields.
pub fn sync_tables_auto_with_opts(
    doc_xml: &str,
    scope: TableScope,
    opts: &EditOptions,
    xref_opts: &XrefOptions,
) -> Result<(String, TableSyncReport), ReviewError> {
    let (xml, outcome) =
        sync_caption_domain_auto_with_opts(doc_xml, CaptionDomain::table(scope), opts, xref_opts)?;
    Ok((xml, outcome.into_table_report(scope)))
}

/// Backward-compatible wrapper using `XrefOptions::default()`.
pub fn sync_tables_auto(
    doc_xml: &str,
    scope: TableScope,
    opts: &EditOptions,
) -> Result<(String, TableSyncReport), ReviewError> {
    sync_tables_auto_with_opts(doc_xml, scope, opts, &XrefOptions::default())
}

fn adjust_table_word_plurality(word: &str, new_expr: &str) -> String {
    if is_single_xref_expr(new_expr, true) {
        match word {
            "Tables" => "Table".to_string(),
            "tables" => "table".to_string(),
            "Tabs." => "Tab.".to_string(),
            "Tabs" => "Tab".to_string(),
            "tabs." => "tab.".to_string(),
            "tabs" => "tab".to_string(),
            _ => word.to_string(),
        }
    } else {
        word.to_string()
    }
}

/// Physically deletes and/or reorders table+caption blocks by label and auto-syncs all references.
pub fn reorder_tables_by_label(
    doc_xml: &str,
    scope: TableScope,
    new_order: Option<&[String]>,
    delete_labels: &[String],
    opts: &EditOptions,
    xref_opts: &XrefOptions,
) -> Result<(String, TableReorderReport), ReviewError> {
    let (xml, outcome) = reorder_caption_domain_by_label(
        doc_xml,
        CaptionDomain::table(scope),
        new_order,
        delete_labels,
        opts,
        xref_opts,
    )?;
    Ok((xml, outcome.into_table_report(scope)))
}

/// Backward-compatible wrapper using numeric IDs.
pub fn reorder_tables(
    doc_xml: &str,
    scope: TableScope,
    new_order: Option<&[usize]>,
    delete_nums: &[usize],
    opts: &EditOptions,
) -> Result<(String, TableReorderReport), ReviewError> {
    let ord_strings: Option<Vec<String>> =
        new_order.map(|s| s.iter().map(ToString::to_string).collect());
    let del_strings: Vec<String> = delete_nums.iter().map(ToString::to_string).collect();
    reorder_tables_by_label(
        doc_xml,
        scope,
        ord_strings.as_deref(),
        &del_strings,
        opts,
        &XrefOptions::default(),
    )
}

/// Upgrades plain-text table captions into Word native bookmarks + `SEQ` fields and single prose mentions into `REF \h`.
pub fn link_table_xrefs_with_opts(
    doc_xml: &str,
    scope: TableScope,
    xref_opts: &XrefOptions,
) -> Result<(String, LinkTableXrefReport), ReviewError> {
    let (xml, outcome) =
        link_caption_domain_xrefs_with_opts(doc_xml, CaptionDomain::table(scope), xref_opts)?;
    Ok((xml, outcome.into_table_report(scope)))
}

/// Backward-compatible wrapper using `XrefOptions::default()`.
pub fn link_table_xrefs(
    doc_xml: &str,
    scope: TableScope,
) -> Result<(String, LinkTableXrefReport), ReviewError> {
    link_table_xrefs_with_opts(doc_xml, scope, &XrefOptions::default())
}

// ---------------------------------------------------------------------------
// Equation cross-reference engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EquationKind {
    EqArr,
    Caption,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EquationBlock {
    pub number: usize,
    #[serde(default)]
    pub label: String,
    pub kind: EquationKind,
    pub para_idx: usize,
    pub span: ByteSpan,
    pub num_text_span: Option<ByteSpan>,
    pub bookmark_name: Option<String>,
    pub seq_field_idx: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EquationSyncReport {
    #[serde(default)]
    pub numbering_mode: String,
    pub equations_detected: usize,
    pub number_mapping: Vec<(usize, usize)>,
    #[serde(default)]
    pub label_mapping: Vec<(String, String)>,
    pub eq_arr_updated: usize,
    pub replacements: usize,
    pub paragraphs_modified: usize,
    pub changes: Vec<RenumberEdit>,
    pub dangling_refs: Vec<DanglingRef>,
    pub native_xrefs_updated: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkEquationXrefReport {
    pub equations_linked: usize,
    pub prose_refs_linked: usize,
    pub bookmarks_created: Vec<String>,
}

#[derive(Debug, Clone)]
struct MathTextTok {
    raw_span: ByteSpan,
    text: String,
    in_paren_delim: bool,
}

fn find_eq_arr_label(doc_xml: &str, para_span: ByteSpan) -> Option<(LabelKey, ByteSpan)> {
    let base = para_span.start;
    let para_xml = para_span.slice(doc_xml);
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut eq_arr_depth = 0usize;
    let mut top_e_depth = 0usize;
    let mut skip_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut in_mt = false;
    let mut d_stack: Vec<(bool, char, char)> = Vec::new();
    let mut tokens: Vec<MathTextTok> = Vec::new();

    static ID_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let id_re = ID_RE
        .get_or_init(|| {
            Regex::new(r"^([Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+|[Ss]?\d+)$").ok()
        })
        .as_ref()?;
    static HASH_ID_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let hash_id_re = HASH_ID_RE
        .get_or_init(|| {
            Regex::new(
                r"^#\s*[\(（]\s*([Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+|[Ss]?\d+)\s*[\)）]\s*$",
            )
            .ok()
        })
        .as_ref()?;

    let extract_from_tokens = |toks: &[MathTextTok]| -> Option<(LabelKey, ByteSpan)> {
        if toks.is_empty() {
            return None;
        }
        // Pattern 1: `<m:t>#</m:t>` followed by `<m:d><m:e>...` containing `N` or `1-2`
        for win_idx in 0..toks.len().saturating_sub(1) {
            let prev = &toks[win_idx];
            if prev.text.trim_end().ends_with('#') && toks[win_idx + 1].in_paren_delim {
                // Collect consecutive tokens inside same delimiter
                let mut combined = String::new();
                let mut sub_toks = Vec::new();
                for t in toks.iter().skip(win_idx + 1) {
                    if !t.in_paren_delim {
                        break;
                    }
                    let start = combined.len();
                    combined.push_str(&t.text);
                    sub_toks.push((t, start, combined.len()));
                }
                let trimmed = combined.trim();
                if id_re.is_match(trimmed)
                    && let Ok(key) = LabelKey::parse(trimmed)
                {
                    if sub_toks.len() == 1 {
                        let tok = sub_toks[0].0;
                        let raw = tok.raw_span.slice(doc_xml);
                        if let Some(pos) = raw.find(trimmed) {
                            return Some((
                                key,
                                ByteSpan {
                                    start: tok.raw_span.start + pos,
                                    end: tok.raw_span.start + pos + trimmed.len(),
                                },
                            ));
                        }
                    } else if key.chapter.is_some() {
                        // Chapter-numbered inside multiple <m:t>: update only the final seq <m:t> if it holds seq digits
                        if let Some((last_tok, _, _)) = sub_toks.last() {
                            let lt = last_tok.text.trim();
                            if lt == key.seq.to_string() {
                                let raw = last_tok.raw_span.slice(doc_xml);
                                if let Some(pos) = raw.find(lt) {
                                    return Some((
                                        key,
                                        ByteSpan {
                                            start: last_tok.raw_span.start + pos,
                                            end: last_tok.raw_span.start + pos + lt.len(),
                                        },
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        // Pattern 2: `#(1)` or `#(1-2)` in single or adjacent `<m:t>` tokens
        if let Some(hash_idx) = toks.iter().rposition(|t| t.text.contains('#')) {
            let mut joined = String::new();
            let mut ranges: Vec<(usize, usize, usize)> = Vec::new();
            for (idx, t) in toks.iter().enumerate().skip(hash_idx) {
                let start = joined.len();
                joined.push_str(&t.text);
                ranges.push((idx, start, joined.len()));
            }
            if let Some(hash_pos) = joined.rfind('#')
                && let Some(caps) = hash_id_re.captures(&joined[hash_pos..])
            {
                let m = caps.get(1)?;
                let abs_num_start = hash_pos + m.start();
                let abs_num_end = hash_pos + m.end();
                let key = LabelKey::parse(m.as_str()).ok()?;
                for &(tok_idx, s, e) in &ranges {
                    if abs_num_start >= s && abs_num_end <= e {
                        let tok = &toks[tok_idx];
                        let raw = tok.raw_span.slice(doc_xml);
                        let offset_in_tok = abs_num_start - s;
                        if raw.get(offset_in_tok..offset_in_tok + m.as_str().len())
                            == Some(m.as_str())
                        {
                            return Some((
                                key,
                                ByteSpan {
                                    start: tok.raw_span.start + offset_in_tok,
                                    end: tok.raw_span.start + offset_in_tok + m.as_str().len(),
                                },
                            ));
                        }
                    }
                }
                if key.chapter.is_some() {
                    let seq_str = key.seq.to_string();
                    if let Some(abs_seq_start) = abs_num_end.checked_sub(seq_str.len())
                        && abs_seq_start >= abs_num_start
                    {
                        for &(tok_idx, s, e) in &ranges {
                            if abs_seq_start >= s && abs_num_end <= e {
                                let tok = &toks[tok_idx];
                                let raw = tok.raw_span.slice(doc_xml);
                                let offset_in_tok = abs_seq_start - s;
                                if raw.get(offset_in_tok..offset_in_tok + seq_str.len())
                                    == Some(seq_str.as_str())
                                {
                                    return Some((
                                        key,
                                        ByteSpan {
                                            start: tok.raw_span.start + offset_in_tok,
                                            end: tok.raw_span.start + offset_in_tok + seq_str.len(),
                                        },
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        None
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let Ok(ev) = reader.read_event() else {
            return None;
        };
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth += 1,
                "w:del" | "w:moveFrom" if fallback_depth == 0 => del_depth += 1,
                "w:txbxContent" if fallback_depth == 0 && del_depth == 0 => txbx_depth += 1,
                _ if fallback_depth > 0 || del_depth > 0 || txbx_depth > 0 => {}
                "m:eqArr" => {
                    eq_arr_depth += 1;
                    tokens.clear();
                }
                "m:eqArrPr" | "m:ctrlPr" | "m:rPr" | "w:rPr" if eq_arr_depth > 0 => {
                    skip_depth += 1;
                }
                "m:e" if eq_arr_depth > 0 && skip_depth == 0 => top_e_depth += 1,
                "m:d" if eq_arr_depth > 0 && skip_depth == 0 => d_stack.push((false, '(', ')')),
                "m:dPr" if eq_arr_depth > 0 && skip_depth == 0 => {
                    if let Some(d) = d_stack.last_mut() {
                        d.0 = true;
                    }
                }
                "m:t" if eq_arr_depth > 0 && skip_depth == 0 => in_mt = true,
                _ => {}
            },
            Event::Empty(ref e)
                if fallback_depth == 0
                    && del_depth == 0
                    && txbx_depth == 0
                    && eq_arr_depth > 0
                    && skip_depth == 0 =>
            {
                let qn = e.name();
                if qn.as_ref() == "m:begChr" && d_stack.last().is_some_and(|d| d.0) {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "m:val"
                            && let Some(ch) = a.value.chars().next()
                            && let Some(d) = d_stack.last_mut()
                        {
                            d.1 = ch;
                        }
                    }
                } else if qn.as_ref() == "m:endChr" && d_stack.last().is_some_and(|d| d.0) {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "m:val"
                            && let Some(ch) = a.value.chars().next()
                            && let Some(d) = d_stack.last_mut()
                        {
                            d.2 = ch;
                        }
                    }
                }
            }
            Event::Text(ref e)
                if fallback_depth == 0
                    && del_depth == 0
                    && txbx_depth == 0
                    && in_mt
                    && eq_arr_depth > 0
                    && skip_depth == 0 =>
            {
                let text = e.xml10_content().into_owned();
                let in_paren_delim = d_stack.last().is_some_and(|&(_, b, end_c)| {
                    (b == '(' || b == '（') && (end_c == ')' || end_c == '）')
                });
                tokens.push(MathTextTok {
                    raw_span: ByteSpan {
                        start: base + ev_start,
                        end: base + ev_end,
                    },
                    text,
                    in_paren_delim,
                });
            }
            Event::GeneralRef(ref e)
                if fallback_depth == 0
                    && del_depth == 0
                    && txbx_depth == 0
                    && in_mt
                    && eq_arr_depth > 0
                    && skip_depth == 0 =>
            {
                let text = wordx_span::decode_general_ref(e).ok()?.into_owned();
                let in_paren_delim = d_stack.last().is_some_and(|&(_, b, end_c)| {
                    (b == '(' || b == '（') && (end_c == ')' || end_c == '）')
                });
                tokens.push(MathTextTok {
                    raw_span: ByteSpan {
                        start: base + ev_start,
                        end: base + ev_end,
                    },
                    text,
                    in_paren_delim,
                });
            }
            Event::End(ref e) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                "w:del" | "w:moveFrom" if fallback_depth == 0 => {
                    del_depth = del_depth.saturating_sub(1);
                }
                "w:txbxContent" if fallback_depth == 0 && del_depth == 0 => {
                    txbx_depth = txbx_depth.saturating_sub(1);
                }
                _ if fallback_depth > 0 || del_depth > 0 || txbx_depth > 0 => {}
                "m:t" => in_mt = false,
                "m:eqArrPr" | "m:ctrlPr" | "m:rPr" | "w:rPr" if eq_arr_depth > 0 => {
                    skip_depth = skip_depth.saturating_sub(1);
                }
                "m:dPr" if eq_arr_depth > 0 && skip_depth == 0 => {
                    if let Some(d) = d_stack.last_mut() {
                        d.0 = false;
                    }
                }
                "m:d" if eq_arr_depth > 0 && skip_depth == 0 => {
                    d_stack.pop();
                }
                "m:e" if eq_arr_depth > 0 && skip_depth == 0 => {
                    top_e_depth = top_e_depth.saturating_sub(1);
                    if top_e_depth == 0 {
                        if let Some(found) = extract_from_tokens(&tokens) {
                            return Some(found);
                        }
                        tokens.clear();
                    }
                }
                "m:eqArr" => {
                    if let Some(found) = extract_from_tokens(&tokens) {
                        return Some(found);
                    }
                    tokens.clear();
                    eq_arr_depth = eq_arr_depth.saturating_sub(1);
                }
                _ => {}
            },
            _ => {}
        }
    }
    None
}

fn build_eq_caption_regex() -> Result<&'static Regex, ReviewError> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^((?i:Equations?|Eqns?\.?|Eqs?\.?)|公式|方程|等式|式)\s*([\(（]?)([Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+|[Ss]?\d+)([\)）]?)",
        )
        .ok()
    })
    .as_ref()
    .ok_or_else(|| ReviewError::Edit("failed to compile equation caption regex".into()))
}

fn compile_eq_prose_regex(chapter_mode: bool) -> Result<Regex, ReviewError> {
    let core = r"(?i:Equations?|Eqns?\.?|Eqs?\.?)|公式|方程|等式|式";
    let num_pat = if chapter_mode {
        let one = r"(?:[\(（]\s*[Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?\s*[\)）]|[Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?)";
        format!(
            r"(?:{one})(?:\s*(?:[–~～,、，]|-|至|到|\bto\b|\band\b|和|与|及|&)\s*(?:(?i:and)\s+|和\s*)?(?:{one}))*|[\(（]\s*[Ss]?(?:[A-Za-z]+|\d+)[-–\u{{2010}}\u{{2011}}\u{{2212}}\.]\d+(?:\s*(?:[–~～,、，]|-|至|到|\bto\b|\band\b|和|与|及|&)\s*(?:(?i:and)\s+|和\s*)?[Ss]?(?:[A-Za-z]+|\d+)[-–\u{{2010}}\u{{2011}}\u{{2212}}\.]\d+)*\s*[\)）]"
        )
    } else {
        let one = r"(?:[\(（]\s*[Ss]?\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?\s*[\)）]|[Ss]?\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?)";
        format!(
            r"(?:{one})(?:\s*(?:[–~～,、，]|-|至|到|\bto\b|\band\b|和|与|及|&)\s*(?:(?i:and)\s+|和\s*)?(?:{one}))*|[\(（]\s*[Ss]?\d+(?:\s*(?:[–~～,、，]|-|至|到|\bto\b|\band\b|和|与|及|&)\s*(?:(?i:and)\s+|和\s*)?[Ss]?\d+)*\s*[\)）]"
        )
    };
    let pat = format!(r"({core})(\s*)({num_pat})");
    Regex::new(&pat).map_err(|e| ReviewError::Edit(e.to_string()))
}

fn build_eq_prose_regex(chapter_mode: bool) -> Result<&'static Regex, ReviewError> {
    static CH_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static FL_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let slot = if chapter_mode { &CH_RE } else { &FL_RE };
    slot.get_or_init(|| compile_eq_prose_regex(chapter_mode).ok())
        .as_ref()
        .ok_or_else(|| ReviewError::Edit("failed to compile equation prose regex".into()))
}

fn compile_eq_single_link_regex(chapter_mode: bool) -> Result<Regex, ReviewError> {
    let id_pat = if chapter_mode {
        r"([\(（]?)([Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+)((?:[a-zA-Z]+)?[\)）]?)"
    } else {
        r"([\(（]?)([Ss]?\d+)((?:[a-zA-Z]+)?[\)）]?)"
    };
    let pat = format!(r"((?i:Equations?|Eqns?\.?|Eqs?\.?)|公式|方程|等式|式)(\s*){id_pat}");
    Regex::new(&pat).map_err(|e| ReviewError::Edit(e.to_string()))
}

fn build_eq_single_link_regex(chapter_mode: bool) -> Result<&'static Regex, ReviewError> {
    static CH_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static FL_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let slot = if chapter_mode { &CH_RE } else { &FL_RE };
    slot.get_or_init(|| compile_eq_single_link_regex(chapter_mode).ok())
        .as_ref()
        .ok_or_else(|| ReviewError::Edit("failed to compile equation link regex".into()))
}

/// Detects numbered display `<m:eqArr>` `#(n)` / `#(1-2)` equations and caption equations in document order.
pub fn detect_equation_blocks_with_opts(
    doc_xml: &str,
    index: &DocumentIndex,
    opts: &XrefOptions,
) -> Result<Vec<EquationBlock>, ReviewError> {
    let ctx = XrefScanContext::new(doc_xml, index, false)?;
    detect_equation_blocks_with_ctx(doc_xml, index, opts, &ctx)
}

fn detect_equation_blocks_with_ctx(
    doc_xml: &str,
    index: &DocumentIndex,
    _opts: &XrefOptions,
    ctx: &XrefScanContext,
) -> Result<Vec<EquationBlock>, ReviewError> {
    let cap_re = build_eq_caption_regex()?;
    let trailing_paren_re = eq_trailing_paren_regex()
        .ok_or_else(|| ReviewError::Edit("failed to compile trailing paren regex".into()))?;

    let mut blocks = Vec::new();
    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        if ctx.para_starts_with_protected_field(doc_xml, index, p_idx) {
            continue;
        }

        if para.has_math
            && let Some((key, num_span)) = find_eq_arr_label(doc_xml, para.span)
        {
            blocks.push(EquationBlock {
                number: key.seq,
                label: key.canonical_id(),
                kind: EquationKind::EqArr,
                para_idx: p_idx,
                span: para.span,
                num_text_span: Some(num_span),
                bookmark_name: ctx.first_bookmark_name(index, p_idx).map(str::to_owned),
                seq_field_idx: None,
            });
            continue;
        }

        let trimmed = para.final_text.trim();
        let find_eq_seq = || {
            ctx.find_seq_field_in_para(index, p_idx, |id| {
                id.eq_ignore_ascii_case("Equation")
                    || id.eq_ignore_ascii_case("Eq")
                    || id.eq_ignore_ascii_case("Eqn")
            })
        };

        if let Some(caps) = cap_re.captures(trimmed)
            && let (Some(full_m), Some(core_m), Some(raw_id_m)) =
                (caps.get(0), caps.get(1), caps.get(3))
        {
            let core = core_m.as_str();
            let raw_id = raw_id_m.as_str();
            let close_p = caps.get(4).map(|m| m.as_str()).unwrap_or("");
            let Ok(key) = LabelKey::parse(raw_id) else {
                continue;
            };
            let end_off = full_m.end();
            let after_num = &trimmed[end_off..];
            let is_cn = is_cjk_prefix_char(core);
            let seq_field = find_eq_seq();
            let has_cap = !close_p.is_empty()
                || is_caption_tail_valid(after_num, is_cn, seq_field.is_some(), para.has_math);
            if !has_cap {
                continue;
            }
            blocks.push(EquationBlock {
                number: key.seq,
                label: key.canonical_id(),
                kind: EquationKind::Caption,
                para_idx: p_idx,
                span: para.span,
                num_text_span: None,
                bookmark_name: ctx.first_bookmark_name(index, p_idx).map(str::to_owned),
                seq_field_idx: seq_field.map(|f| f.index),
            });
            continue;
        }

        if let Some(caps) = trailing_paren_re.captures(trimmed)
            && let Some(raw_m) = caps.get(2)
        {
            let seq_field = find_eq_seq();
            let row_has_math = para.in_table && ctx.row_has_math(para.table_idx, para.row_idx);
            let adj_has_math = (p_idx > 0
                && index.paragraphs[p_idx - 1].has_math
                && index.paragraphs[p_idx - 1].final_text.trim().is_empty())
                || (p_idx + 1 < index.paragraphs.len()
                    && index.paragraphs[p_idx + 1].has_math
                    && index.paragraphs[p_idx + 1].final_text.trim().is_empty());

            if (para.has_math || seq_field.is_some() || row_has_math || adj_has_math)
                && let Ok(key) = LabelKey::parse(raw_m.as_str())
            {
                blocks.push(EquationBlock {
                    number: key.seq,
                    label: key.canonical_id(),
                    kind: EquationKind::Caption,
                    para_idx: p_idx,
                    span: para.span,
                    num_text_span: None,
                    bookmark_name: ctx.first_bookmark_name(index, p_idx).map(str::to_owned),
                    seq_field_idx: seq_field.map(|f| f.index),
                });
            }
        }
    }

    Ok(blocks)
}

/// Backward-compatible equation detector.
pub fn detect_equation_blocks(
    doc_xml: &str,
    index: &DocumentIndex,
) -> Result<Vec<EquationBlock>, ReviewError> {
    detect_equation_blocks_with_opts(doc_xml, index, &XrefOptions::default())
}

/// Automatically computes equation renumbering (supporting flat `#(n)` and chapter-numbered `#(1-2)` / `式(1-2)`).
pub fn sync_equations_auto_with_opts(
    doc_xml: &str,
    opts: &EditOptions,
    xref_opts: &XrefOptions,
) -> Result<(String, EquationSyncReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let blocks = detect_equation_blocks_with_opts(doc_xml, &index, xref_opts)?;
    let parsed_labels: Vec<LabelKey> = blocks
        .iter()
        .filter_map(|b| LabelKey::parse(&b.label).ok())
        .collect();
    let mode = resolve_numbering_mode(xref_opts.numbering, &parsed_labels);
    let (id_map, mapping_pairs, label_pairs) = compute_group_mapping(&parsed_labels, mode);

    if blocks.is_empty() {
        let (after_native, native_rep) = sync_native_xrefs(doc_xml)?;
        let final_xml = if native_rep.seq_updated + native_rep.ref_updated > 0 {
            after_native
        } else {
            doc_xml.to_string()
        };
        return Ok((
            final_xml,
            EquationSyncReport {
                numbering_mode: mode.as_str().to_string(),
                equations_detected: 0,
                number_mapping: mapping_pairs,
                label_mapping: label_pairs,
                eq_arr_updated: 0,
                replacements: 0,
                paragraphs_modified: 0,
                changes: Vec::new(),
                dangling_refs: native_rep.broken_refs,
                native_xrefs_updated: native_rep.seq_updated + native_rep.ref_updated,
            },
        ));
    }

    let ref_re = build_eq_prose_regex(mode == NumberingMode::Chapter)?;
    let trailing_cap_re = eq_trailing_paren_regex()
        .ok_or_else(|| ReviewError::Edit("failed to compile trailing cap regex".into()))?;

    let caption_para_map: HashMap<usize, &EquationBlock> =
        blocks.iter().map(|b| (b.para_idx, b)).collect();

    let mut tb = TrackChangeBuilder::new(
        &opts.author,
        opts.resolved_date(),
        index.revision_stats.max_id,
    );
    let mut patches = PatchSet::new();
    let mut eq_arr_updated = 0usize;
    let mut native_xrefs_updated = 0usize;
    let mut changes = Vec::new();
    let mut dangling_refs = Vec::new();
    let mut modified_paras = BTreeSet::new();

    let mut eq_bm_to_new: HashMap<String, LabelKey> = HashMap::new();
    let mut eq_seq_to_new: HashMap<usize, LabelKey> = HashMap::new();
    for (blk, old_lbl) in blocks.iter().zip(parsed_labels.iter()) {
        if let Some(new_lbl) = id_map.get(&old_lbl.norm_key()) {
            if let Some(ref bm) = blk.bookmark_name {
                eq_bm_to_new.insert(bm.clone(), new_lbl.clone());
            }
            if let Some(fi) = blk.seq_field_idx {
                eq_seq_to_new.insert(fi, new_lbl.clone());
            }
        }
    }

    // Update <m:eqArr> numbers directly on their <m:t> span
    for (blk, old_lbl) in blocks.iter().zip(parsed_labels.iter()) {
        if blk.kind == EquationKind::EqArr
            && let (Some(num_span), Some(new_lbl)) =
                (blk.num_text_span, id_map.get(&old_lbl.norm_key()))
            && old_lbl.norm_key() != new_lbl.norm_key()
        {
            let old_slice = num_span.slice(doc_xml);
            let rep_str = if old_slice == old_lbl.seq.to_string() && new_lbl.chapter.is_some() {
                new_lbl.seq.to_string()
            } else {
                new_lbl.format_with_sep(old_lbl.sep)
            };
            patches.replace(num_span, rep_str.clone());
            eq_arr_updated += 1;
            modified_paras.insert(blk.para_idx);
            changes.push(RenumberEdit {
                para_index: blk.para_idx,
                before: format!("#({})", old_lbl.canonical_id()),
                after: format!("#({})", new_lbl.canonical_id()),
            });
        }
    }

    let bm_names: HashSet<&str> = index.bookmarks.iter().map(|b| b.name.as_str()).collect();
    native_xrefs_updated += update_caption_seq_and_ref_fields(
        doc_xml,
        &index,
        &eq_seq_to_new,
        &eq_bm_to_new,
        &bm_names,
        "_RefWordxEq",
        mode,
        &mut patches,
        &mut modified_paras,
        &mut dangling_refs,
    );

    let toc_para_flags = build_toc_para_flags(&index);
    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        if toc_para_flags.get(p_idx).copied().unwrap_or(false) {
            continue;
        }
        let final_text = para.final_text.trim();
        let is_plain_trailing_cap = caption_para_map.get(&p_idx).is_some_and(|b| {
            b.kind == EquationKind::Caption
                && b.seq_field_idx.is_none()
                && trailing_cap_re.is_match(final_text)
        });
        if !is_plain_trailing_cap
            && (final_text.is_empty()
                || !final_text.as_bytes().iter().any(|b| b.is_ascii_digit())
                || !ref_re.is_match(final_text))
        {
            continue;
        }
        let style = extract_para_style_template(para.span.slice(doc_xml));
        let clusters = extract_editable_clusters_with_context(
            doc_xml,
            para.span,
            false,
            index.incoming_complex_fields(para.span.start),
        )?;

        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_edits: Vec<(usize, usize, String, String)> = Vec::new();

            if is_plain_trailing_cap {
                let trimmed = hay.trim();
                if let Some(caps) = trailing_cap_re.captures(trimmed)
                    && let (Some(open_m), Some(raw_m), Some(close_m)) =
                        (caps.get(1), caps.get(2), caps.get(3))
                {
                    let open_p = open_m.as_str();
                    let raw_id = raw_m.as_str();
                    let close_p = close_m.as_str();
                    if let Ok(old_key) = LabelKey::parse(raw_id)
                        && let Some(new_lbl) = id_map.get(&old_key.norm_key())
                    {
                        let new_id = new_lbl.format_with_sep(old_key.sep);
                        let after = format!("{open_p}{new_id}{close_p}");
                        if after != trimmed {
                            let lead = hay.len() - hay.trim_start().len();
                            local_edits.push((
                                lead,
                                lead + trimmed.len(),
                                trimmed.to_string(),
                                after,
                            ));
                        }
                    }
                }
            }

            if local_edits.is_empty() {
                for caps in ref_re.captures_iter(hay) {
                    let (Some(full), Some(eq_m), Some(space_m), Some(num_m)) =
                        (caps.get(0), caps.get(1), caps.get(2), caps.get(3))
                    else {
                        continue;
                    };
                    let eq_word = eq_m.as_str();
                    let space = space_m.as_str();
                    let num_expr = num_m.as_str();

                    if is_cjk_prefix_char(eq_word) {
                        if eq_word == "式"
                            && has_bad_prev_cjk(hay, full.start(), "", BAD_PREV_CHARS_SHI)
                        {
                            continue;
                        }
                    } else if !has_english_word_boundary(hay, full.start()) {
                        continue;
                    }

                    let is_chinese = is_cjk_prefix_char(eq_word);
                    if let Some(new_expr) = rewrite_equation_expr_with_mode(
                        num_expr,
                        &id_map,
                        mode,
                        p_idx,
                        full.as_str(),
                        is_chinese,
                        &mut dangling_refs,
                    ) {
                        let adjusted_word = adjust_eq_word_plurality(eq_word, &new_expr);
                        let replacement = format!("{adjusted_word}{space}{new_expr}");
                        push_cluster_replacement_edit(
                            &mut local_edits,
                            full.start(),
                            full.end(),
                            full.as_str(),
                            replacement,
                        );
                    }
                }
            }

            apply_cluster_renumber_edits(
                &cluster,
                &style.run_style,
                p_idx,
                &local_edits,
                opts.track_changes,
                &mut tb,
                &mut changes,
                &mut modified_paras,
                &mut patches,
            )?;
        }
    }

    let final_xml = apply_patches_or_keep(doc_xml, patches)?;

    Ok((
        final_xml,
        EquationSyncReport {
            numbering_mode: mode.as_str().to_string(),
            equations_detected: blocks.len(),
            number_mapping: mapping_pairs,
            label_mapping: label_pairs,
            eq_arr_updated,
            replacements: changes.len(),
            paragraphs_modified: modified_paras.len(),
            changes,
            dangling_refs,
            native_xrefs_updated,
        },
    ))
}

/// Backward-compatible wrapper using `XrefOptions::default()`.
pub fn sync_equations_auto(
    doc_xml: &str,
    opts: &EditOptions,
) -> Result<(String, EquationSyncReport), ReviewError> {
    sync_equations_auto_with_opts(doc_xml, opts, &XrefOptions::default())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EqParenStyle {
    EachParen(char, char),
    OuterParen(char, char),
    Plain,
}

fn rewrite_equation_expr_with_mode(
    expr: &str,
    id_map: &HashMap<(Option<String>, usize), LabelKey>,
    mode: NumberingMode,
    para_index: usize,
    full_match: &str,
    is_chinese: bool,
    dangling: &mut Vec<DanglingRef>,
) -> Option<String> {
    let trimmed = expr.trim();
    let (open_ch, close_ch) = if trimmed.starts_with('（') || trimmed.contains('（') {
        ('（', '）')
    } else {
        ('(', ')')
    };

    static SINGLE_PAREN_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let single_paren_re = SINGLE_PAREN_RE
        .get_or_init(|| {
            Regex::new(
                r"^[\(（]\s*([Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+|[Ss]?\d+)([a-zA-Z]+(?:[–-][a-zA-Z]+)?)?\s*[\)）]$",
            )
            .ok()
        })
        .as_ref()?;
    if let Some(caps) = single_paren_re.captures(trimmed) {
        let raw_id = caps.get(1)?.as_str();
        let suffix = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let key = LabelKey::parse(raw_id).ok()?;
        let effective_key = if mode == NumberingMode::Flat {
            LabelKey::flat(key.seq)
        } else {
            key.clone()
        };
        if mode == NumberingMode::Chapter || effective_key.chapter.is_none() {
            return match id_map.get(&effective_key.norm_key()) {
                Some(new_lbl) => {
                    let s_pref = if raw_id.starts_with('S') { "S" } else { "" };
                    Some(format!(
                        "{open_ch}{s_pref}{}{suffix}{close_ch}",
                        new_lbl.format_with_sep(effective_key.sep)
                    ))
                }
                None => {
                    dangling.push(DanglingRef {
                        para_index,
                        text: full_match.to_string(),
                        missing_number: Some(effective_key.seq),
                        reason: format!(
                            "equation {} no longer exists in document",
                            effective_key.canonical_id()
                        ),
                    });
                    None
                }
            };
        }
    }

    if mode != NumberingMode::Chapter {
        static SINGLE_PLAIN_RE: OnceLock<Option<Regex>> = OnceLock::new();
        let single_plain_re = SINGLE_PLAIN_RE
            .get_or_init(|| Regex::new(r"^[Ss]?(\d+)([a-zA-Z]+(?:[–-][a-zA-Z]+)?)?$").ok())
            .as_ref()?;
        if let Some(caps) = single_plain_re.captures(trimmed) {
            let old_n = caps.get(1)?.as_str().parse::<usize>().ok()?;
            let suffix = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            return match id_map.get(&(None, old_n)) {
                Some(new_lbl) => Some(format!("{}{suffix}", new_lbl.seq)),
                None => {
                    dangling.push(DanglingRef {
                        para_index,
                        text: full_match.to_string(),
                        missing_number: Some(old_n),
                        reason: format!("equation {old_n} no longer exists in document"),
                    });
                    None
                }
            };
        }
    } else {
        static SINGLE_PLAIN_CH_RE: OnceLock<Option<Regex>> = OnceLock::new();
        let single_plain_ch_re = SINGLE_PLAIN_CH_RE
            .get_or_init(|| {
                Regex::new(
                    r"^[Ss]?([A-Za-z]+|\d+)([-–\u{2010}\u{2011}\u{2212}\.])(\d+)([a-zA-Z]+(?:[–-][a-zA-Z]+)?)?$",
                )
                .ok()
            })
            .as_ref()?;
        if let Some(caps) = single_plain_ch_re.captures(trimmed) {
            let key = LabelKey::chaptered(
                caps.get(1)?.as_str(),
                caps.get(2)?.as_str().chars().next()?,
                caps.get(3)?.as_str().parse::<usize>().ok()?,
            );
            let suffix = caps.get(4).map(|m| m.as_str()).unwrap_or("");
            return match id_map.get(&key.norm_key()) {
                Some(new_lbl) => Some(format!("{}{suffix}", new_lbl.format_with_sep(key.sep))),
                None => {
                    dangling.push(DanglingRef {
                        para_index,
                        text: full_match.to_string(),
                        missing_number: Some(key.seq),
                        reason: format!(
                            "equation {} no longer exists in document",
                            key.canonical_id()
                        ),
                    });
                    None
                }
            };
        }
    }

    let paren_style = if (trimmed.starts_with('(') && trimmed.ends_with(')'))
        || (trimmed.starts_with('（') && trimmed.ends_with('）'))
    {
        let inner = &trimmed[open_ch.len_utf8()..trimmed.len() - close_ch.len_utf8()];
        if !inner.contains('(')
            && !inner.contains(')')
            && !inner.contains('（')
            && !inner.contains('）')
        {
            EqParenStyle::OuterParen(open_ch, close_ch)
        } else {
            EqParenStyle::EachParen(open_ch, close_ch)
        }
    } else if trimmed.contains('(') || trimmed.contains('（') {
        EqParenStyle::EachParen(open_ch, close_ch)
    } else {
        EqParenStyle::Plain
    };

    let range_sep = detect_preferred_range_sep(trimmed);
    let use_cn = is_chinese && !trimmed.contains("and");

    if mode == NumberingMode::Chapter {
        static PAIR_RE: OnceLock<Option<Regex>> = OnceLock::new();
        let pair_re = PAIR_RE
            .get_or_init(|| {
                Regex::new(
                    r"[\(（]?([Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+)[\)）]?\s*(?:[–~～]|-|至|到|\bto\b)\s*[\(（]?([Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+)[\)）]?|[\(（]?([Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+)[\)）]?",
                )
                .ok()
            })
            .as_ref()?;
        let mut expanded = Vec::new();
        for caps in pair_re.captures_iter(trimmed) {
            if let (Some(a), Some(b)) = (caps.get(1), caps.get(2)) {
                let la = LabelKey::parse(a.as_str()).ok()?;
                let lb = LabelKey::parse(b.as_str()).ok()?;
                if la.chapter.as_deref().map(str::to_ascii_uppercase)
                    == lb.chapter.as_deref().map(str::to_ascii_uppercase)
                    && la.seq <= lb.seq
                    && lb.seq - la.seq <= 100
                {
                    let ch = la.chapter.clone().unwrap_or_default();
                    let sep = la.sep.unwrap_or('-');
                    for s in la.seq..=lb.seq {
                        expanded.push(LabelKey::chaptered(ch.clone(), sep, s));
                    }
                } else {
                    expanded.push(la);
                    expanded.push(lb);
                }
            } else if let Some(s) = caps.get(3) {
                expanded.push(LabelKey::parse(s.as_str()).ok()?);
            }
        }
        let mut mapped: Vec<(LabelKey, char)> = Vec::new();
        let mut seen = HashSet::new();
        for old_k in expanded {
            let orig_sep = old_k.sep.unwrap_or('-');
            match id_map.get(&old_k.norm_key()) {
                Some(new_k) => {
                    if seen.insert(new_k.norm_key()) {
                        mapped.push((new_k.clone(), orig_sep));
                    }
                }
                None => dangling.push(DanglingRef {
                    para_index,
                    text: full_match.to_string(),
                    missing_number: Some(old_k.seq),
                    reason: format!(
                        "equation {} inside '{full_match}' was deleted",
                        old_k.canonical_id()
                    ),
                }),
            }
        }
        if mapped.is_empty() {
            return None;
        }
        return Some(format_eq_mapped_chapter(
            &mapped,
            paren_style,
            range_sep,
            use_cn,
        ));
    }

    static TOKEN_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let token_re = TOKEN_RE
        .get_or_init(|| {
            Regex::new(
                r"[\(（]?[Ss]?(\d+)[\)）]?\s*(?:[–~～\-]|至|到|\bto\b)\s*[\(（]?[Ss]?(\d+)[\)）]?|[\(（]?[Ss]?(\d+)[\)）]?",
            )
            .ok()
        })
        .as_ref()?;
    let mut expanded = Vec::new();
    for caps in token_re.captures_iter(trimmed) {
        if let (Some(a), Some(b)) = (caps.get(1), caps.get(2)) {
            let start = a.as_str().parse::<usize>().ok()?;
            let end = b.as_str().parse::<usize>().ok()?;
            if start <= end && end - start <= 100 {
                for n in start..=end {
                    expanded.push(n);
                }
            } else {
                expanded.push(start);
                expanded.push(end);
            }
        } else if let Some(n_m) = caps.get(3) {
            expanded.push(n_m.as_str().parse::<usize>().ok()?);
        }
    }

    let mut mapped = Vec::new();
    for old_n in expanded {
        match id_map.get(&(None, old_n)) {
            Some(new_lbl) => mapped.push(new_lbl.seq),
            None => dangling.push(DanglingRef {
                para_index,
                text: full_match.to_string(),
                missing_number: Some(old_n),
                reason: format!("equation {old_n} inside '{full_match}' was deleted"),
            }),
        }
    }

    if mapped.is_empty() {
        return None;
    }

    mapped.sort_unstable();
    mapped.dedup();
    let flat_labels: Vec<(LabelKey, char)> = mapped
        .into_iter()
        .map(|s| (LabelKey::flat(s), '-'))
        .collect();
    Some(format_eq_mapped_chapter(
        &flat_labels,
        paren_style,
        range_sep,
        use_cn,
    ))
}

fn format_eq_mapped_chapter(
    mapped: &[(LabelKey, char)],
    paren_style: EqParenStyle,
    range_sep: &str,
    use_cn: bool,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < mapped.len() {
        let (ref start_lbl, start_sep) = mapped[i];
        let mut end_idx = i;
        while end_idx + 1 < mapped.len() {
            let (ref prev_lbl, _) = mapped[end_idx];
            let (ref next_lbl, _) = mapped[end_idx + 1];
            if prev_lbl.chapter.as_deref().map(str::to_ascii_uppercase)
                == next_lbl.chapter.as_deref().map(str::to_ascii_uppercase)
                && next_lbl.seq == prev_lbl.seq + 1
            {
                end_idx += 1;
            } else {
                break;
            }
        }
        let s_str = start_lbl.format_with_sep(Some(start_sep));
        let e_str = mapped[end_idx].0.format_with_sep(Some(mapped[end_idx].1));
        match paren_style {
            EqParenStyle::Plain | EqParenStyle::OuterParen(_, _) => {
                if end_idx > i {
                    parts.push(format!("{s_str}{range_sep}{e_str}"));
                } else {
                    parts.push(s_str);
                }
            }
            EqParenStyle::EachParen(o, c) => {
                if end_idx > i {
                    parts.push(format!("{o}{s_str}{c}{range_sep}{o}{e_str}{c}"));
                } else {
                    parts.push(format!("{o}{s_str}{c}"));
                }
            }
        }
        i = end_idx + 1;
    }

    let joined = join_formatted_range_parts(&parts, use_cn);

    match paren_style {
        EqParenStyle::OuterParen(o, c) => format!("{o}{joined}{c}"),
        _ => joined,
    }
}

fn adjust_eq_word_plurality(word: &str, new_expr: &str) -> String {
    if is_single_xref_expr(new_expr, false) {
        match word {
            "Eqs." => "Eq.".to_string(),
            "Eqs" => "Eq".to_string(),
            "eqs." => "eq.".to_string(),
            "eqs" => "eq".to_string(),
            "Eqns." => "Eqn.".to_string(),
            "Eqns" => "Eqn".to_string(),
            "eqns." => "eqn.".to_string(),
            "eqns" => "eqn".to_string(),
            "Equations" => "Equation".to_string(),
            "equations" => "equation".to_string(),
            _ => word.to_string(),
        }
    } else {
        word.to_string()
    }
}

/// Bookmarks display `<m:eqArr>` equations and caption equations (`SEQ Equation`),
/// and upgrades single prose mentions (including Chinese `式(1-2)` & English `Eq. (1a)`) into `REF _RefWordxEq... \h`.
pub fn link_equation_xrefs_with_opts(
    doc_xml: &str,
    xref_opts: &XrefOptions,
) -> Result<(String, LinkEquationXrefReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let blocks = detect_equation_blocks_with_opts(doc_xml, &index, xref_opts)?;
    if blocks.is_empty() {
        return Ok((
            doc_xml.to_string(),
            LinkEquationXrefReport {
                equations_linked: 0,
                prose_refs_linked: 0,
                bookmarks_created: Vec::new(),
            },
        ));
    }

    let parsed_labels: Vec<LabelKey> = blocks
        .iter()
        .filter_map(|b| LabelKey::parse(&b.label).ok())
        .collect();
    let mode = resolve_numbering_mode(xref_opts.numbering, &parsed_labels);

    let mut next_bm_id = next_bookmark_id(&index);
    let mut next_rev_id = index.revision_stats.max_id + 1;
    let mut eq_to_bm: HashMap<(Option<String>, usize), String> = HashMap::new();
    let mut eq_para_set: HashSet<usize> = HashSet::new();
    for (b, key) in blocks.iter().zip(parsed_labels.iter()) {
        eq_para_set.insert(b.para_idx);
        let bm = b
            .bookmark_name
            .clone()
            .unwrap_or_else(|| format!("_RefWordxEq{}", key.bookmark_suffix()));
        eq_to_bm.insert(key.norm_key(), bm);
    }

    let cap_prefix_re = build_eq_caption_regex()?;
    let trailing_paren_re = eq_trailing_paren_regex()
        .ok_or_else(|| ReviewError::Edit("failed to compile trailing paren regex".into()))?;
    let prose_single_re = build_eq_single_link_regex(mode == NumberingMode::Chapter)?;
    static EQ_COMPOUND_AFTER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let compound_after_re = EQ_COMPOUND_AFTER_RE
        .get_or_init(|| {
            Regex::new(
                r"^(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?\s*(?:[–~～,、，]|-|至|到|\bto\b|\band\b|和|与|及|&)\s*(?:(?i:and)\s+|和\s*)?[\(（]?(?:[Ss]?(?:[A-Za-z]+|\d+)[-–\u{2010}\u{2011}\u{2212}\.]\d+|[Ss]?\d+)",
            )
            .ok()
        })
        .as_ref()
        .ok_or_else(|| ReviewError::Edit("failed to compile eq compound-after regex".into()))?;

    let mut patches = PatchSet::new();
    let mut equations_linked = 0usize;
    let mut prose_refs_linked = 0usize;
    let mut bookmarks_created = Vec::new();

    let toc_para_flags = build_toc_para_flags(&index);
    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        if toc_para_flags.get(p_idx).copied().unwrap_or(false) {
            continue;
        }

        if eq_para_set.contains(&p_idx) {
            let Some(blk) = blocks.iter().find(|b| b.para_idx == p_idx) else {
                continue;
            };
            let blk_key = LabelKey::parse(&blk.label)?;
            match blk.kind {
                EquationKind::EqArr => {
                    if blk.bookmark_name.is_none()
                        && let Some(m_span) = index
                            .math_spans
                            .iter()
                            .filter(|m| m.para_idx == Some(p_idx))
                            .max_by_key(|m| m.is_display)
                    {
                        let bm_name = eq_to_bm[&blk_key.norm_key()].clone();
                        let bm_id = next_bm_id;
                        next_bm_id += 1;
                        patches.insert_at(
                            m_span.span.start,
                            format!(
                                r#"<w:bookmarkStart w:id="{bm_id}" w:name="{}"/>"#,
                                escape_xml_attr(&bm_name)
                            ),
                        );
                        patches.insert_at(
                            m_span.span.end,
                            format!(r#"<w:bookmarkEnd w:id="{bm_id}"/>"#),
                        );
                        bookmarks_created.push(bm_name);
                        equations_linked += 1;
                    }
                }
                EquationKind::Caption => {
                    if blk.seq_field_idx.is_some() {
                        continue;
                    }
                    let clusters = extract_editable_clusters_with_context(
                        doc_xml,
                        para.span,
                        false,
                        index.incoming_complex_fields(para.span.start),
                    )?;
                    let bm_name = eq_to_bm[&blk_key.norm_key()].clone();
                    if let Some(first_cluster) = clusters.first() {
                        let hay = &first_cluster.combined_text;
                        let trimmed_lead = hay.len() - hay.trim_start().len();
                        if !first_cluster.runs.is_empty()
                            && let Some(caps) = cap_prefix_re.captures(&hay[trimmed_lead..])
                            && let (Some(m_full), Some(id_match)) = (caps.get(0), caps.get(3))
                        {
                            let abs_start = trimmed_lead + m_full.start();
                            let abs_end = trimmed_lead + m_full.end();
                            let raw_id = id_match.as_str();
                            let (prefix_end_rel, seq_num_str) = if blk_key.chapter.is_some() {
                                let (after_sep, tail) = split_chapter_sep_tail(raw_id);
                                (id_match.start() + after_sep, tail)
                            } else {
                                (id_match.start(), raw_id)
                            };
                            let prefix_str = &hay[trimmed_lead..trimmed_lead + prefix_end_rel];
                            let suffix_str = caps.get(4).map(|m| m.as_str()).unwrap_or("");

                            let bm_id = next_bm_id;
                            next_bm_id += 1;
                            bookmarks_created.push(bm_name.clone());
                            equations_linked += 1;

                            let (patch_span, xml) = build_caption_seq_cluster_xml(
                                first_cluster,
                                abs_start,
                                abs_end,
                                prefix_str,
                                "Equation",
                                seq_num_str,
                                suffix_str,
                                bm_id,
                                &bm_name,
                                &mut next_rev_id,
                            );
                            patches.replace(patch_span, xml);
                            continue;
                        }
                    }
                    if let Some(last_cluster) = clusters.last()
                        && !last_cluster.runs.is_empty()
                    {
                        let hay = &last_cluster.combined_text;
                        let trimmed_lead = hay.len() - hay.trim_start().len();
                        let trimmed = hay.trim();
                        if let Some(caps) = trailing_paren_re.captures(trimmed)
                            && let (Some(open_m), Some(raw_m), Some(close_m)) =
                                (caps.get(1), caps.get(2), caps.get(3))
                        {
                            let open_p = open_m.as_str();
                            let raw_id = raw_m.as_str();
                            let close_p = close_m.as_str();
                            let (chap_prefix, seq_num_str) = if blk_key.chapter.is_some() {
                                let (after_sep, tail) = split_chapter_sep_tail(raw_id);
                                (&raw_id[..after_sep], tail)
                            } else {
                                ("", raw_id)
                            };
                            let bm_id = next_bm_id;
                            next_bm_id += 1;
                            bookmarks_created.push(bm_name.clone());
                            equations_linked += 1;

                            let (patch_span, xml) = build_caption_seq_cluster_xml(
                                last_cluster,
                                trimmed_lead,
                                trimmed_lead + trimmed.len(),
                                &format!("{open_p}{chap_prefix}"),
                                "Equation",
                                seq_num_str,
                                close_p,
                                bm_id,
                                &bm_name,
                                &mut next_rev_id,
                            );
                            patches.replace(patch_span, xml);
                        }
                    }
                }
            }
            continue;
        }

        let final_text = para.final_text.trim();
        if final_text.is_empty()
            || !final_text.as_bytes().iter().any(|b| b.is_ascii_digit())
            || !prose_single_re.is_match(final_text)
        {
            continue;
        }
        let clusters = extract_editable_clusters_with_context(
            doc_xml,
            para.span,
            false,
            index.incoming_complex_fields(para.span.start),
        )?;

        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_matches: Vec<(usize, usize, String, String)> = Vec::new();
            for caps in prose_single_re.captures_iter(hay) {
                let (Some(full), Some(core_m), Some(id_m)) =
                    (caps.get(0), caps.get(1), caps.get(4))
                else {
                    continue;
                };
                let core = core_m.as_str();
                if is_cjk_prefix_char(core) {
                    if core == "式" && has_bad_prev_cjk(hay, full.start(), "", BAD_PREV_CHARS_SHI)
                    {
                        continue;
                    }
                } else if !has_english_word_boundary(hay, full.start()) {
                    continue;
                }

                let raw_id = id_m.as_str();
                let suffix = caps.get(5).map(|m| m.as_str()).unwrap_or("");

                if compound_after_re.is_match(&hay[full.end()..]) {
                    continue;
                }

                let Ok(key) = LabelKey::parse(raw_id) else {
                    continue;
                };
                let Some(bm) = eq_to_bm.get(&key.norm_key()) else {
                    continue;
                };

                // Preserve subpanel letters like `3a` outside REF when unparenthesized,
                // or inside `Eq. (3a)` keep full `(3a)` or `(3)a` depending on form.
                let link_end =
                    if !suffix.is_empty() && !suffix.ends_with(')') && !suffix.ends_with('）') {
                        id_m.end()
                    } else {
                        full.end()
                    };
                local_matches.push((
                    full.start(),
                    link_end,
                    hay[full.start()..link_end].to_string(),
                    bm.clone(),
                ));
            }
            if local_matches.is_empty() {
                continue;
            }

            let (patch_span, xml) =
                build_linked_prose_cluster_xml(&cluster, &local_matches, &mut next_rev_id);
            prose_refs_linked += local_matches.len();
            patches.replace(patch_span, xml);
        }
    }

    let updated = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };

    Ok((
        updated,
        LinkEquationXrefReport {
            equations_linked,
            prose_refs_linked,
            bookmarks_created,
        },
    ))
}

/// Backward-compatible wrapper using `XrefOptions::default()`.
pub fn link_equation_xrefs(doc_xml: &str) -> Result<(String, LinkEquationXrefReport), ReviewError> {
    link_equation_xrefs_with_opts(doc_xml, &XrefOptions::default())
}

// ---------------------------------------------------------------------------
// Native SEQ / REF field inspection & syncing
// ---------------------------------------------------------------------------

fn build_complex_field_with_display_xml(
    rpr_xml: &str,
    instr: &str,
    display_runs_xml: &str,
) -> String {
    format!(
        "<w:r>{rpr}<w:fldChar w:fldCharType=\"begin\"/></w:r>\
         <w:r>{rpr}<w:instrText xml:space=\"preserve\">{instr}</w:instrText></w:r>\
         <w:r>{rpr}<w:fldChar w:fldCharType=\"separate\"/></w:r>\
         {display_runs_xml}\
         <w:r>{rpr}<w:fldChar w:fldCharType=\"end\"/></w:r>",
        rpr = rpr_xml,
        instr = escape_xml_text(instr),
    )
}

fn build_complex_field(rpr_xml: &str, instr: &str, display: &str) -> String {
    build_complex_field_with_display_xml(
        rpr_xml,
        instr,
        &build_run_with_rpr_xml(Some(rpr_xml), display, false),
    )
}

/// Lists all native `SEQ`, `REF`, and `PAGEREF` fields plus broken bookmark detection.
pub fn list_xrefs(index: &DocumentIndex) -> Vec<XrefEntry> {
    let bm_names: HashSet<&str> = index.bookmarks.iter().map(|b| b.name.as_str()).collect();
    let mut out = Vec::new();
    for f in &index.fields {
        if let Some(seq_id) = parse_seq_identifier(&f.instr_text) {
            out.push(XrefEntry {
                kind: "SEQ".to_string(),
                field_index: f.index,
                para_index: f.para_idx,
                target: seq_id,
                display_text: f.display_text.trim().to_string(),
                broken: false,
            });
        } else if let Some((kind, target)) = parse_ref_target(&f.instr_text) {
            let broken = !bm_names.contains(target.as_str());
            out.push(XrefEntry {
                kind,
                field_index: f.index,
                para_index: f.para_idx,
                target,
                display_text: f.display_text.trim().to_string(),
                broken,
            });
        }
    }
    out
}

/// Recomputes cached display runs for all native `SEQ` fields and updates `REF`/`PAGEREF` fields.
pub fn sync_native_xrefs(doc_xml: &str) -> Result<(String, XrefSyncReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    #[derive(Clone, Copy)]
    struct IndexedSeqField {
        start: usize,
        end: usize,
        field_order: usize,
        new_n: usize,
    }

    let mut seq_counters: HashMap<String, usize> = HashMap::new();
    let mut seq_new_numbers: HashMap<usize, usize> = HashMap::new();
    let mut seq_hidden: HashSet<usize> = HashSet::new();
    let mut seq_by_start: Vec<IndexedSeqField> = Vec::new();
    let mut seq_first_by_para: HashMap<Option<usize>, usize> = HashMap::new();

    for (field_order, f) in index.fields.iter().enumerate() {
        if !f.balanced {
            continue;
        }
        if let Some(seq_info) = parse_seq_details(&f.instr_text) {
            let key = seq_info.identifier.to_ascii_lowercase();
            let c = seq_counters.entry(key).or_insert(0);
            if let Some(reset_val) = seq_info.reset_val {
                *c = reset_val;
            } else if !seq_info.repeat_current {
                *c += 1;
            }
            seq_new_numbers.insert(f.index, *c);
            seq_by_start.push(IndexedSeqField {
                start: f.full_span.start,
                end: f.full_span.end,
                field_order,
                new_n: *c,
            });
            seq_first_by_para.entry(f.para_idx).or_insert(*c);
            if seq_info.hidden {
                seq_hidden.insert(f.index);
            }
        }
    }
    seq_by_start.sort_unstable_by_key(|s| (s.start, s.field_order));

    let page_breaks = compute_page_breaks(doc_xml);
    let mut bm_names: HashSet<&str> = HashSet::with_capacity(index.bookmarks.len());
    let mut bm_to_label: HashMap<String, LabelKey> = HashMap::new();
    let mut bm_to_page: HashMap<String, (usize, usize)> = HashMap::new();
    static LEAD_NUM_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let lead_num_re = LEAD_NUM_RE
        .get_or_init(|| {
            Regex::new(r"([A-Za-z]+|\d+)([-–\u{2010}\u{2011}\u{2212}\.])(\d+)|(\d+)").ok()
        })
        .as_ref()
        .ok_or_else(|| ReviewError::Edit("failed to compile lead-num regex".into()))?;
    for bm in &index.bookmarks {
        bm_names.insert(bm.name.as_str());
        let page = page_at_offset(&page_breaks, bm.start_span.start);
        bm_to_page.insert(bm.name.clone(), (page, bm.start_span.start));

        let mut resolved = if let Some(end_sp) = bm.end_span {
            let pos = seq_by_start.partition_point(|s| s.start < bm.start_span.start);
            let mut best: Option<(usize, usize)> = None;
            for s in &seq_by_start[pos..] {
                if s.start > end_sp.end {
                    break;
                }
                #[cfg(test)]
                XREF_BM_FIELD_CHECKS.with(|c| c.set(c.get() + 1));
                if s.end <= end_sp.end
                    && best.is_none_or(|(best_order, _)| s.field_order < best_order)
                {
                    best = Some((s.field_order, s.new_n));
                }
            }
            best.map(|(_, new_n)| LabelKey::flat(new_n))
        } else {
            #[cfg(test)]
            XREF_BM_FIELD_CHECKS.with(|c| c.set(c.get() + 1));
            seq_first_by_para
                .get(&bm.para_idx)
                .map(|&new_n| LabelKey::flat(new_n))
        };
        if resolved.is_none()
            && let Some(p_idx) = bm.para_idx
            && let Some(p) = index.paragraphs.get(p_idx)
        {
            if p.has_math
                && let Some((eq_lbl, _)) = find_eq_arr_label(doc_xml, p.span)
            {
                resolved = Some(eq_lbl);
            }
            if resolved.is_none()
                && let Some(m) = lead_num_re.find(&p.final_text)
            {
                resolved = LabelKey::parse(m.as_str()).ok();
            }
        }
        if let Some(lbl) = resolved {
            bm_to_label.insert(bm.name.clone(), lbl);
        }
    }

    let mut patches = PatchSet::new();
    let mut seq_updated = 0usize;
    let mut ref_updated = 0usize;
    let mut pageref_updated = 0usize;
    let mut broken_refs = Vec::new();

    for f in &index.fields {
        if !f.balanced {
            continue;
        }
        if let Some(&new_n) = seq_new_numbers.get(&f.index) {
            if seq_hidden.contains(&f.index) {
                if !f.display_text.trim().is_empty()
                    && let Some((span, xml)) = build_field_display_replacement(doc_xml, f, "")
                {
                    patches.replace(span, xml);
                    seq_updated += 1;
                }
            } else {
                let new_disp = new_n.to_string();
                if f.display_text.trim() != new_disp
                    && let Some((span, xml)) =
                        build_field_display_replacement(doc_xml, f, &new_disp)
                {
                    patches.replace(span, xml);
                    seq_updated += 1;
                }
            }
        } else if let Some((kind, target)) = parse_ref_target(&f.instr_text) {
            if kind == "REF" {
                if let Some(new_lbl) = bm_to_label.get(&target) {
                    let new_disp = if new_lbl.chapter.is_some() {
                        format_label_for_display_change(
                            &f.display_text,
                            new_lbl,
                            NumberingMode::Chapter,
                        )
                    } else {
                        replace_first_number(&f.display_text, new_lbl.seq)
                    };
                    if new_disp != f.display_text
                        && let Some((span, xml)) =
                            build_field_display_replacement(doc_xml, f, &new_disp)
                    {
                        patches.replace(span, xml);
                        ref_updated += 1;
                    }
                } else if !bm_names.contains(target.as_str()) {
                    broken_refs.push(DanglingRef {
                        para_index: f.para_idx.unwrap_or(0),
                        text: f.display_text.trim().to_string(),
                        missing_number: None,
                        reason: format!("bookmark '{target}' no longer exists"),
                    });
                }
            } else if kind == "PAGEREF" {
                if let Some(&(target_page, bm_start)) = bm_to_page.get(&target) {
                    let new_disp = if has_pageref_relative_switch(&f.instr_text) {
                        let field_page = page_at_offset(&page_breaks, f.full_span.start);
                        if target_page == field_page {
                            if bm_start < f.full_span.start {
                                "above".to_string()
                            } else if bm_start > f.full_span.end {
                                "below".to_string()
                            } else {
                                format!("on page {target_page}")
                            }
                        } else {
                            format!("on page {target_page}")
                        }
                    } else {
                        replace_last_number(&f.display_text, target_page)
                    };
                    if new_disp != f.display_text
                        && let Some((span, xml)) =
                            build_field_display_replacement(doc_xml, f, &new_disp)
                    {
                        patches.replace(span, xml);
                        pageref_updated += 1;
                    }
                } else {
                    broken_refs.push(DanglingRef {
                        para_index: f.para_idx.unwrap_or(0),
                        text: f.display_text.trim().to_string(),
                        missing_number: None,
                        reason: format!("PAGEREF bookmark '{target}' no longer exists"),
                    });
                }
            }
        }
    }

    let updated = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };

    Ok((
        updated,
        XrefSyncReport {
            seq_updated,
            ref_updated,
            pageref_updated,
            broken_refs,
        },
    ))
}

// ---------------------------------------------------------------------------
// Pure-Rust TOC / TOF / LOT cached population & SDT TOC refresh
// ---------------------------------------------------------------------------

/// Options controlling [`sync_toc_fields_with_opts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocSyncOptions {
    /// Optional outline level range override (e.g. `"1-2"`, `"1-3"`, `"1-4"`).
    /// When `None`, each TOC field's own `\o "min-max"` switch is used (default `"1-3"`).
    #[serde(default)]
    pub levels: Option<String>,
    /// Optional caption label override for TOF/LOT fields (e.g. `"Figure"`, `"Extended Data Fig."`, `"图"`, `"表"`).
    /// When `None`, each TOF/LOT field's own `\c "<label>"` switch is used.
    #[serde(default)]
    pub label: Option<String>,
    /// When `true`, compute the sync report without mutating `doc_xml`.
    #[serde(default)]
    pub dry_run: bool,
}

/// Summary returned by [`sync_toc_fields`] and [`sync_toc_fields_with_opts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocSyncReport {
    pub toc_fields_found: usize,
    pub toc_fields_updated: usize,
    pub sdt_toc_fields_updated: usize,
    pub entries_populated: usize,
    pub bookmarks_created: Vec<String>,
    pub dry_run: bool,
}

enum TocTargetKind {
    Outline { min_level: u8, max_level: u8 },
    Caption { label: String },
}

struct ParsedTocInstruction {
    target: TocTargetKind,
}

struct TocEntryItem {
    text: String,
    style_id: String,
    bookmark: String,
    page: usize,
}

fn tokenize_field_instruction(instr: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = instr.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
                tokens.push(std::mem::take(&mut cur));
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn parse_toc_field_instruction(instr: &str) -> Option<ParsedTocInstruction> {
    let tokens = tokenize_field_instruction(instr);
    let kw = tokens.first()?.to_ascii_uppercase();
    if !matches!(kw.as_str(), "TOC" | "TOF" | "LOT") {
        return None;
    }

    let mut levels: Option<(u8, u8)> = None;
    let mut caption_label: Option<String> = None;

    let mut i = 1usize;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok.eq_ignore_ascii_case("\\o") {
            if let Some(next) = tokens.get(i + 1)
                && !next.starts_with('\\')
                && let Ok(parsed) = crate::styles::parse_toc_level_range(next)
            {
                levels = Some(parsed);
                i += 2;
                continue;
            }
            levels.get_or_insert((1, 9));
            i += 1;
            continue;
        } else if tok.eq_ignore_ascii_case("\\c") || tok.eq_ignore_ascii_case("\\a") {
            if let Some(next) = tokens.get(i + 1)
                && !next.starts_with('\\')
            {
                let trimmed = next.trim();
                if !trimmed.is_empty() {
                    caption_label = Some(trimmed.to_string());
                }
                i += 2;
                continue;
            }
            i += 1;
            continue;
        } else if matches!(
            tok.to_ascii_lowercase().as_str(),
            "\\t" | "\\p" | "\\s" | "\\d" | "\\f" | "\\l" | "\\b"
        ) {
            if tokens.get(i + 1).is_some_and(|n| !n.starts_with('\\')) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        i += 1;
    }

    let target = if let Some(lbl) = caption_label {
        TocTargetKind::Caption { label: lbl }
    } else if kw == "TOF" {
        TocTargetKind::Caption {
            label: "Figure".to_string(),
        }
    } else if kw == "LOT" {
        TocTargetKind::Caption {
            label: "Table".to_string(),
        }
    } else {
        let (min_level, max_level) = levels.unwrap_or((1, 3));
        TocTargetKind::Outline {
            min_level,
            max_level,
        }
    };

    Some(ParsedTocInstruction { target })
}

pub(crate) fn has_toc_field_for_kind(
    index: &DocumentIndex,
    kind: crate::styles::TocKind,
    label: Option<&str>,
) -> bool {
    let target_label = match kind {
        crate::styles::TocKind::Toc => None,
        crate::styles::TocKind::Tof => Some(
            label
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Figure"),
        ),
        crate::styles::TocKind::Lot => Some(
            label
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Table"),
        ),
    };
    index.fields.iter().any(|f| {
        if !f.balanced {
            return false;
        }
        let Some(spec) = parse_toc_field_instruction(&f.instr_text) else {
            return false;
        };
        match (kind, spec.target) {
            (crate::styles::TocKind::Toc, TocTargetKind::Outline { .. }) => true,
            (
                crate::styles::TocKind::Tof | crate::styles::TocKind::Lot,
                TocTargetKind::Caption { label: existing },
            ) => target_label.is_some_and(|want| existing.trim().eq_ignore_ascii_case(want)),
            _ => false,
        }
    })
}

#[cfg(test)]
thread_local! {
    static SDT_SPAN_PARSE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static XREF_BM_FIELD_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TOC_CAPTION_FIELD_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TOC_BM_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn find_sdt_content_spans(doc_xml: &str) -> Result<Vec<(ByteSpan, bool)>, ReviewError> {
    #[cfg(test)]
    SDT_SPAN_PARSE_CALLS.with(|c| c.set(c.get() + 1));

    struct SdtFrame {
        in_pr: bool,
        is_toc_gallery: bool,
        content_start: Option<usize>,
    }

    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<SdtFrame> = Vec::new();
    let mut out = Vec::new();
    let mut fallback_depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:sdt" => stack.push(SdtFrame {
                        in_pr: false,
                        is_toc_gallery: false,
                        content_start: None,
                    }),
                    "w:sdtPr" => {
                        if let Some(top) = stack.last_mut() {
                            top.in_pr = true;
                        }
                    }
                    "w:sdtContent" => {
                        if let Some(top) = stack.last_mut() {
                            top.content_start = Some(ev_end);
                        }
                    }
                    "w:docPartGallery" => {
                        if let Some(top) = stack.last_mut()
                            && top.in_pr
                            && let Some(val) = attr_str_val(e, &["w:val", "val"])
                        {
                            let low = val.trim().to_ascii_lowercase();
                            if low.contains("table of contents")
                                || low.contains("table of figures")
                                || low.contains("table of tables")
                            {
                                top.is_toc_gallery = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                if e.name().as_ref() == "w:docPartGallery"
                    && let Some(top) = stack.last_mut()
                    && top.in_pr
                    && let Some(val) = attr_str_val(e, &["w:val", "val"])
                {
                    let low = val.trim().to_ascii_lowercase();
                    if low.contains("table of contents")
                        || low.contains("table of figures")
                        || low.contains("table of tables")
                    {
                        top.is_toc_gallery = true;
                    }
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:sdtPr" => {
                        if let Some(top) = stack.last_mut() {
                            top.in_pr = false;
                        }
                    }
                    "w:sdtContent" => {
                        if let Some(top) = stack.last_mut()
                            && let Some(start) = top.content_start.take()
                        {
                            out.push((
                                ByteSpan {
                                    start,
                                    end: ev_start,
                                },
                                top.is_toc_gallery,
                            ));
                        }
                    }
                    "w:sdt" => {
                        stack.pop();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(out)
}

fn infer_toc_heading_level_from_style(raw: &str) -> Option<u8> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("heading")
        && let Ok(lvl) = rest.trim().parse::<u8>()
        && (1..=9).contains(&lvl)
    {
        return Some(lvl);
    }
    if let Some(rest) = trimmed.strip_prefix("标题")
        && let Ok(lvl) = rest.trim().parse::<u8>()
        && (1..=9).contains(&lvl)
    {
        return Some(lvl);
    }
    None
}

fn resolve_para_toc_outline_level(
    doc_xml: &str,
    para: &wordx_span::ParagraphSpan,
    styles_cat: Option<&crate::styles::StylesRuntimeCatalog>,
) -> Option<u8> {
    if let Some(explicit) =
        crate::stats::extract_inline_outline_lvl_override(para.span.slice(doc_xml))
    {
        return explicit;
    }
    let sid = para.style.as_deref()?;
    if let Some(cat) = styles_cat {
        let resolved = cat.resolve(sid);
        if let Some(lvl) = resolved.outline_lvl {
            return if lvl <= 8 { Some(lvl + 1) } else { None };
        }
        if let Some(lvl) = resolved
            .name
            .as_deref()
            .and_then(infer_toc_heading_level_from_style)
        {
            return Some(lvl);
        }
    }
    infer_toc_heading_level_from_style(sid)
}

fn is_caption_style_id(
    style_id: Option<&str>,
    styles_cat: Option<&crate::styles::StylesRuntimeCatalog>,
) -> bool {
    let Some(sid) = style_id else {
        return false;
    };
    let low = sid.trim().to_ascii_lowercase();
    if low == "caption" || sid.trim() == "题注" {
        return true;
    }
    if let Some(cat) = styles_cat {
        let res = cat.resolve(sid);
        if let Some(name) = res.name.as_deref() {
            let nlow = name.trim().to_ascii_lowercase();
            if nlow == "caption" || name.trim() == "题注" {
                return true;
            }
        }
    }
    false
}

fn normalize_seq_token(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && *c != '.' && *c != '_' && *c != '-')
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn seq_matches_label(seq_id: &str, label: &str) -> bool {
    if seq_id.eq_ignore_ascii_case(label) {
        return true;
    }
    let norm_seq = normalize_seq_token(seq_id);
    let norm_lbl = normalize_seq_token(label);
    if !norm_seq.is_empty() && norm_seq == norm_lbl {
        return true;
    }
    (norm_lbl == "extendeddatafig" && norm_seq == "extendeddatafigure")
        || (norm_lbl == "extendeddatafigure" && norm_seq == "extendeddatafig")
}

fn build_caption_label_prefix_regex(label: &str) -> Result<Regex, ReviewError> {
    let trimmed = label.trim();
    let pat = if trimmed.eq_ignore_ascii_case("Figure") {
        r"^(?i:Figures?|Figs?\.?)\s*([Ss]?(?:[A-Za-z]+[-–\u{2010}\u{2011}\u{2212}\.]\d+|\d+[-–\u{2010}\u{2011}\u{2212}\.]\d+|\d+))".to_string()
    } else if trimmed.eq_ignore_ascii_case("Table") {
        r"^(?i:Tables?|Tbls?\.?)\s*([Ss]?(?:[A-Za-z]+[-–\u{2010}\u{2011}\u{2212}\.]\d+|\d+[-–\u{2010}\u{2011}\u{2212}\.]\d+|\d+))".to_string()
    } else if trimmed.eq_ignore_ascii_case("Extended Data Fig.")
        || trimmed.eq_ignore_ascii_case("Extended Data Figure")
    {
        r"^(?i:Extended\s+Data\s+Fig(?:ure|\.)?|ED\s+Fig\.?)\s*([Ss]?(?:[A-Za-z]+[-–\u{2010}\u{2011}\u{2212}\.]\d+|\d+[-–\u{2010}\u{2011}\u{2212}\.]\d+|\d+))"
            .to_string()
    } else {
        let words: Vec<String> = trimmed
            .split_whitespace()
            .map(|w| {
                if let Some(stem) = w.strip_suffix('.') {
                    format!(r"{}\.?", regex::escape(stem))
                } else {
                    regex::escape(w)
                }
            })
            .collect();
        let core = words.join(r"\s+");
        format!(
            r"^({core})\s*([Ss]?(?:[A-Za-z]+[-–\u{{2010}}\u{{2011}}\u{{2212}}\.]\d+|\d+[-–\u{{2010}}\u{{2011}}\u{{2212}}\.]\d+|\d+))"
        )
    };
    Regex::new(&pat).map_err(|e| ReviewError::Edit(e.to_string()))
}

fn starts_en_prose_verb_tail(tail: &str) -> bool {
    let lower = tail.trim_start().to_ascii_lowercase();
    [
        "shows ",
        "illustrates ",
        "presents ",
        "displays ",
        "summarizes ",
        "compares ",
        "gives ",
        "indicates ",
        "demonstrates ",
        "reveals ",
        "depicts ",
        "lists ",
        "is ",
        "are ",
        "was ",
        "were ",
        "can ",
        "may ",
        "suggests ",
        "highlights ",
    ]
    .iter()
    .any(|v| lower.starts_with(v))
}

fn collect_caption_candidates(
    index: &DocumentIndex,
    styles_cat: Option<&crate::styles::StylesRuntimeCatalog>,
    excluded_paras: &HashSet<usize>,
    seq_ids_by_para: &HashMap<usize, Vec<String>>,
    label: &str,
) -> Result<Vec<(usize, String)>, ReviewError> {
    let cap_re = build_caption_label_prefix_regex(label)?;
    let label_is_cjk = is_cjk_prefix_char(label);
    let mut out = Vec::new();

    for para in &index.paragraphs {
        if para.in_textbox || excluded_paras.contains(&para.index) {
            continue;
        }
        let trimmed = para.final_text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let has_seq = seq_ids_by_para.get(&para.index).is_some_and(|ids| {
            ids.iter().any(|id| {
                #[cfg(test)]
                TOC_CAPTION_FIELD_CHECKS.with(|c| c.set(c.get() + 1));
                seq_matches_label(id, label)
            })
        });
        let has_cap_style = is_caption_style_id(para.style.as_deref(), styles_cat);
        if para.in_table && !has_seq && !has_cap_style {
            continue;
        }
        if has_seq {
            out.push((para.index, trimmed.to_string()));
            continue;
        }
        let Some(m) = cap_re.find(trimmed) else {
            continue;
        };
        let after_num = &trimmed[m.end()..];
        let is_cn = label_is_cjk || is_cjk_prefix_char(trimmed);
        let tail_ok = is_caption_tail_valid(after_num, is_cn, false, has_cap_style);
        let is_prose_verb = if is_cn {
            starts_with_cjk_body_verb(after_num)
        } else {
            starts_en_prose_verb_tail(after_num)
        };
        if (tail_ok || has_cap_style) && !is_prose_verb {
            out.push((para.index, trimmed.to_string()));
        }
    }

    Ok(out)
}

struct ParaBookmarkIndex<'a> {
    by_para_idx: HashMap<usize, (u8, usize, &'a str)>,
    /// `(start_span.start, start_span.end, prio, bm_order, name)` sorted by `(start_span.start, bm_order)`.
    by_start: Vec<(usize, usize, u8, usize, &'a str)>,
}

impl<'a> ParaBookmarkIndex<'a> {
    fn new(bookmarks: &'a [wordx_span::BookmarkSpan]) -> Self {
        let mut by_para_idx: HashMap<usize, (u8, usize, &'a str)> = HashMap::new();
        let mut by_start: Vec<(usize, usize, u8, usize, &'a str)> =
            Vec::with_capacity(bookmarks.len());

        for (bm_order, bm) in bookmarks.iter().enumerate() {
            if bm.name == "_GoBack" || bm.name.is_empty() {
                continue;
            }
            let prio = if bm.name.starts_with("_Toc") {
                0
            } else if bm.name.starts_with("_Ref") {
                1
            } else if bm.name.starts_with("_Bm") {
                2
            } else {
                3
            };
            let name = bm.name.as_str();
            if let Some(p_idx) = bm.para_idx {
                by_para_idx
                    .entry(p_idx)
                    .and_modify(|cur| {
                        if (prio, bm_order) < (cur.0, cur.1) {
                            *cur = (prio, bm_order, name);
                        }
                    })
                    .or_insert((prio, bm_order, name));
            }
            by_start.push((bm.start_span.start, bm.start_span.end, prio, bm_order, name));
        }

        by_start.sort_unstable_by_key(|b| (b.0, b.3));
        Self {
            by_para_idx,
            by_start,
        }
    }
}

fn find_existing_para_bookmark<'a>(
    bm_index: &ParaBookmarkIndex<'a>,
    para: &wordx_span::ParagraphSpan,
) -> Option<&'a str> {
    #[cfg(test)]
    TOC_BM_CHECKS.with(|c| c.set(c.get() + 1));

    let mut best: Option<(u8, usize, &'a str)> = bm_index.by_para_idx.get(&para.index).copied();
    let pos = bm_index.by_start.partition_point(|b| b.0 < para.span.start);
    for &(start, end, prio, bm_order, name) in &bm_index.by_start[pos..] {
        if start > para.span.end {
            break;
        }
        #[cfg(test)]
        TOC_BM_CHECKS.with(|c| c.set(c.get() + 1));
        if end <= para.span.end && best.is_none_or(|(bp, bo, _)| (prio, bm_order) < (bp, bo)) {
            best = Some((prio, bm_order, name));
        }
    }
    best.map(|(_, _, name)| name)
}

fn para_bookmark_insert_offsets(para_xml: &str, base: usize) -> Option<(usize, usize)> {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut p_open_end: Option<usize> = None;
    let mut ppr_end: Option<usize> = None;
    let mut ppr_depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let Ok(ev) = reader.read_event() else {
            return None;
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 0 && e.name().as_ref() == "w:p" {
                    p_open_end = Some(base + ev_end);
                } else if depth == 1 && e.name().as_ref() == "w:pPr" && ppr_end.is_none() {
                    ppr_depth = 1;
                } else if ppr_depth > 0 {
                    ppr_depth += 1;
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 0 && e.name().as_ref() == "w:p" {
                    return None;
                } else if depth == 1 && e.name().as_ref() == "w:pPr" && ppr_end.is_none() {
                    ppr_end = Some(base + ev_end);
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if ppr_depth > 0 {
                    if ppr_depth == 1 && e.name().as_ref() == "w:pPr" && ppr_end.is_none() {
                        ppr_end = Some(base + ev_end);
                    }
                    ppr_depth -= 1;
                } else if depth == 0 && e.name().as_ref() == "w:p" {
                    let start_off = ppr_end.or(p_open_end)?;
                    let end_off = base + ev_start;
                    if start_off <= end_off {
                        return Some((start_off, end_off));
                    }
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

#[derive(Default)]
struct TocBoundaryScan {
    has_visible: bool,
    open_wrappers: Vec<(String, String)>,
    markers: Vec<String>,
}

fn is_toc_inline_wrapper(tag: &str) -> bool {
    matches!(
        tag,
        "w:ins"
            | "w:moveTo"
            | "w:hyperlink"
            | "w:sdt"
            | "w:sdtContent"
            | "w:smartTag"
            | "w:customXml"
            | "w:dir"
            | "w:bdo"
    )
}

fn is_toc_zero_width_marker(tag: &str) -> bool {
    matches!(
        tag,
        "w:bookmarkStart"
            | "w:bookmarkEnd"
            | "w:commentRangeStart"
            | "w:commentRangeEnd"
            | "w:proofErr"
            | "w:permStart"
            | "w:permEnd"
    )
}

fn scan_toc_prefix_slice(prefix_xml: &str) -> TocBoundaryScan {
    let mut scan = TocBoundaryScan::default();
    let mut reader = Reader::from_str(prefix_xml);
    reader.config_mut().trim_text(false);
    let mut p_open_seen = false;
    let mut ppr_depth = 0usize;
    let mut sdt_pr_depth = 0usize;
    let mut marker_depth = 0usize;
    let mut marker_start = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let Ok(ev) = reader.read_event() else {
            break;
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if !p_open_seen && tag == "w:p" {
                    p_open_seen = true;
                } else if ppr_depth > 0 {
                    ppr_depth += 1;
                } else if sdt_pr_depth > 0 {
                    sdt_pr_depth += 1;
                } else if marker_depth > 0 {
                    marker_depth += 1;
                } else if tag == "w:pPr" {
                    ppr_depth = 1;
                } else if tag == "w:sdtPr" {
                    sdt_pr_depth = 1;
                } else if is_toc_zero_width_marker(tag) {
                    marker_depth = 1;
                    marker_start = ev_start;
                } else if is_toc_inline_wrapper(tag) {
                    scan.open_wrappers
                        .push((tag.to_string(), prefix_xml[ev_start..ev_end].to_string()));
                } else {
                    scan.has_visible = true;
                }
            }
            Event::Empty(ref e) => {
                if ppr_depth > 0 || sdt_pr_depth > 0 || marker_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let tag = qn.as_ref();
                if tag == "w:pPr" || tag == "w:sdtPr" {
                    continue;
                }
                if is_toc_zero_width_marker(tag) {
                    scan.markers.push(prefix_xml[ev_start..ev_end].to_string());
                } else if !is_toc_inline_wrapper(tag) {
                    scan.has_visible = true;
                }
            }
            Event::Text(ref t) => {
                if ppr_depth == 0
                    && sdt_pr_depth == 0
                    && marker_depth == 0
                    && !t.as_ref().bytes().all(|b| b.is_ascii_whitespace())
                {
                    scan.has_visible = true;
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if ppr_depth > 0 {
                    ppr_depth -= 1;
                } else if sdt_pr_depth > 0 {
                    sdt_pr_depth -= 1;
                } else if marker_depth > 0 {
                    marker_depth -= 1;
                    if marker_depth == 0 {
                        scan.markers
                            .push(prefix_xml[marker_start..ev_end].to_string());
                    }
                } else if is_toc_inline_wrapper(tag)
                    && let Some(pos) = scan.open_wrappers.iter().rposition(|(w, _)| w == tag)
                {
                    scan.open_wrappers.remove(pos);
                }
            }
            _ => {}
        }
    }
    scan
}

fn scan_toc_suffix_slice(suffix_xml: &str) -> TocBoundaryScan {
    let mut scan = TocBoundaryScan::default();
    let mut reader = Reader::from_str(suffix_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut marker_depth = 0usize;
    let mut marker_start = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let Ok(ev) = reader.read_event() else {
            break;
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if marker_depth > 0 {
                    marker_depth += 1;
                } else if depth == 0 && is_toc_zero_width_marker(tag) {
                    marker_depth = 1;
                    marker_start = ev_start;
                } else if is_toc_inline_wrapper(tag) {
                    depth += 1;
                } else {
                    scan.has_visible = true;
                    depth += 1;
                }
            }
            Event::Empty(ref e) => {
                if marker_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let tag = qn.as_ref();
                if depth == 0 && is_toc_zero_width_marker(tag) {
                    scan.markers.push(suffix_xml[ev_start..ev_end].to_string());
                } else if !is_toc_inline_wrapper(tag) {
                    scan.has_visible = true;
                }
            }
            Event::Text(ref t) => {
                if marker_depth == 0 && !t.as_ref().bytes().all(|b| b.is_ascii_whitespace()) {
                    scan.has_visible = true;
                }
            }
            Event::End(ref e) => {
                if marker_depth > 0 {
                    marker_depth -= 1;
                    if marker_depth == 0 {
                        scan.markers
                            .push(suffix_xml[marker_start..ev_end].to_string());
                    }
                } else if depth > 0 {
                    depth -= 1;
                } else if e.name().as_ref() == "w:p" {
                    break;
                }
            }
            _ => {}
        }
    }
    scan
}

fn format_toc_token_preserving_quotes(tok: &str) -> String {
    if tok.is_empty() || tok.chars().any(char::is_whitespace) {
        format!(r#""{tok}""#)
    } else {
        tok.to_string()
    }
}

fn rewrite_toc_instr_flags(
    instr: &str,
    override_levels: Option<(u8, u8)>,
    override_label: Option<&str>,
) -> Option<String> {
    if override_levels.is_none() && override_label.is_none() {
        return None;
    }
    let tokens = tokenize_field_instruction(instr);
    let kw = tokens.first()?.to_ascii_uppercase();
    if !matches!(kw.as_str(), "TOC" | "TOF" | "LOT") {
        return None;
    }
    let mut out_tokens: Vec<String> = vec![tokens[0].clone()];
    let mut replaced_levels = false;
    let mut replaced_label = false;

    let mut i = 1usize;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok.eq_ignore_ascii_case("\\o") {
            let has_arg = tokens.get(i + 1).is_some_and(|n| !n.starts_with('\\'));
            if let Some((min_l, max_l)) = override_levels {
                out_tokens.push("\\o".to_string());
                out_tokens.push(format!(r#""{min_l}-{max_l}""#));
                replaced_levels = true;
                i += if has_arg { 2 } else { 1 };
                continue;
            }
            out_tokens.push(tok.to_string());
            if has_arg {
                out_tokens.push(format_toc_token_preserving_quotes(&tokens[i + 1]));
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if tok.eq_ignore_ascii_case("\\c") || tok.eq_ignore_ascii_case("\\a") {
            let has_arg = tokens.get(i + 1).is_some_and(|n| !n.starts_with('\\'));
            if let Some(olbl) = override_label {
                out_tokens.push(tok.to_string());
                out_tokens.push(format!(r#""{olbl}""#));
                replaced_label = true;
                i += if has_arg { 2 } else { 1 };
                continue;
            }
            out_tokens.push(tok.to_string());
            if has_arg {
                out_tokens.push(format_toc_token_preserving_quotes(&tokens[i + 1]));
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if tok.starts_with('\\') {
            out_tokens.push(tok.to_string());
            if matches!(
                tok.to_ascii_lowercase().as_str(),
                "\\t" | "\\p" | "\\s" | "\\d" | "\\f" | "\\l" | "\\b"
            ) && tokens.get(i + 1).is_some_and(|n| !n.starts_with('\\'))
            {
                out_tokens.push(format_toc_token_preserving_quotes(&tokens[i + 1]));
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        out_tokens.push(format_toc_token_preserving_quotes(tok));
        i += 1;
    }

    if let Some((min_l, max_l)) = override_levels
        && !replaced_levels
    {
        out_tokens.insert(1, format!(r#""{min_l}-{max_l}""#));
        out_tokens.insert(1, "\\o".to_string());
    }
    if let Some(olbl) = override_label
        && !replaced_label
    {
        out_tokens.push("\\c".to_string());
        out_tokens.push(format!(r#""{olbl}""#));
    }
    let rebuilt = format!(" {} ", out_tokens.join(" "));
    if rebuilt.trim() != instr.trim() {
        Some(rebuilt)
    } else {
        None
    }
}

fn resolve_toc_entry_style(styles_xml: Option<&str>, canonical: &str) -> String {
    if let Some(sx) = styles_xml
        && let Some(resolved) = crate::styles::resolve_style_id(sx, canonical)
    {
        return resolved;
    }
    canonical.to_string()
}

fn build_toc_entries_xml(
    begin_to_sep_xml: &str,
    end_run_xml: &str,
    entries: &[TocEntryItem],
    first_para_open_tag: &str,
    leading_markers: &str,
    trailing_markers: &str,
    trailing_sect_pr: Option<&str>,
) -> String {
    if entries.is_empty() {
        let ppr = trailing_sect_pr
            .map(|s| format!("<w:pPr>{s}</w:pPr>"))
            .unwrap_or_default();
        return format!(
            "{first_para_open_tag}{ppr}{leading_markers}{begin_to_sep_xml}<w:r><w:t>No table of contents entries found.</w:t></w:r>{end_run_xml}{trailing_markers}</w:p>"
        );
    }

    let mut out = String::new();
    let total = entries.len();
    for (i, entry) in entries.iter().enumerate() {
        let open_p = if i == 0 { first_para_open_tag } else { "<w:p>" };
        let style_attr = escape_xml_attr(&entry.style_id);
        let anchor_attr = escape_xml_attr(&entry.bookmark);
        let sp = space_preserve_attr(&entry.text);
        let text_esc = escape_xml_text(&entry.text);
        let page_str = entry.page.to_string();
        let sect_xml = if i + 1 == total {
            trailing_sect_pr.unwrap_or("")
        } else {
            ""
        };

        out.push_str(open_p);
        out.push_str(&format!(
            r#"<w:pPr><w:pStyle w:val="{style_attr}"/>{sect_xml}</w:pPr>"#
        ));
        if i == 0 {
            out.push_str(leading_markers);
            out.push_str(begin_to_sep_xml);
        }
        out.push_str(&format!(
            concat!(
                r#"<w:hyperlink w:anchor="{anchor}" w:history="1">"#,
                r#"<w:r><w:t{sp}>{text}</w:t></w:r>"#,
                r#"<w:r><w:tab/></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve"> PAGEREF {anchor} \h </w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:t>{page}</w:t></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
                r#"</w:hyperlink>"#,
            ),
            anchor = anchor_attr,
            sp = sp,
            text = text_esc,
            page = page_str,
        ));
        if i + 1 == total {
            out.push_str(end_run_xml);
            out.push_str(trailing_markers);
        }
        out.push_str("</w:p>");
    }
    out
}

fn extract_p_open_tag(para_xml: &str) -> &str {
    para_xml
        .find('>')
        .map(|pos| &para_xml[..=pos])
        .unwrap_or("<w:p>")
}

/// Populates or refreshes all `TOC`, `TOF`, and `LOT` complex fields across `doc_xml`
/// (both at top-level `<w:body>` and wrapped inside `<w:sdt><w:sdtContent>`) using
/// pure-Rust heading/caption collection, safe bookmark reuse/insertion, and page numbers.
pub fn sync_toc_fields(
    doc_xml: &str,
    styles_xml: Option<&str>,
) -> Result<(String, TocSyncReport), ReviewError> {
    sync_toc_fields_with_opts(doc_xml, styles_xml, &TocSyncOptions::default())
}

/// Configurable variant of [`sync_toc_fields`] supporting level/label overrides and `dry_run`.
pub fn sync_toc_fields_with_opts(
    doc_xml: &str,
    styles_xml: Option<&str>,
    opts: &TocSyncOptions,
) -> Result<(String, TocSyncReport), ReviewError> {
    let override_levels = opts
        .levels
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(crate::styles::parse_toc_level_range)
        .transpose()?;
    let override_label = opts
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|lbl| {
            if lbl.contains('"') || lbl.contains('\r') || lbl.contains('\n') {
                return Err(ReviewError::Edit(format!(
                    "invalid TOC caption label '{lbl}': must not contain quotes or newlines"
                )));
            }
            Ok(lbl.to_string())
        })
        .transpose()?;

    let index = DocumentIndex::parse(doc_xml)?;
    let styles_cat = styles_xml
        .map(crate::styles::parse_styles_runtime_catalog)
        .transpose()?;
    let sdt_contents = find_sdt_content_spans(doc_xml)?;

    // Identify all balanced TOC/TOF/LOT fields (outer fields) and track SDT containment.
    struct TocFieldJob<'a> {
        field: &'a FieldSpan,
        spec: ParsedTocInstruction,
        in_sdt: bool,
    }

    let mut jobs: Vec<TocFieldJob<'_>> = Vec::new();
    let mut excluded_paras: HashSet<usize> = HashSet::new();

    for f in &index.fields {
        if !f.balanced {
            continue;
        }
        let Some(mut spec) = parse_toc_field_instruction(&f.instr_text) else {
            continue;
        };
        match (&mut spec.target, override_levels, override_label.as_ref()) {
            (
                TocTargetKind::Outline {
                    min_level,
                    max_level,
                },
                Some((omin, omax)),
                _,
            ) => {
                *min_level = omin;
                *max_level = omax;
            }
            (TocTargetKind::Caption { label }, _, Some(olbl)) => {
                *label = olbl.clone();
            }
            _ => {}
        }
        if let (Some(sp), Some(ep)) = (f.para_idx, f.end_para_idx) {
            for p_idx in sp..=ep {
                excluded_paras.insert(p_idx);
            }
        }
        let in_sdt = sdt_contents
            .iter()
            .any(|(sp, _)| sp.start <= f.full_span.start && f.full_span.end <= sp.end);
        jobs.push(TocFieldJob {
            field: f,
            spec,
            in_sdt,
        });
    }

    // Exclude paragraphs inside TOC/TOF SDTs (e.g. TOCHeading inside sdtContent).
    for (sp, is_toc_gallery) in &sdt_contents {
        if *is_toc_gallery {
            for p in &index.paragraphs {
                if p.span.start >= sp.start && p.span.end <= sp.end {
                    excluded_paras.insert(p.index);
                }
            }
        }
    }

    let toc_fields_found = jobs.len();
    if jobs.is_empty() {
        return Ok((
            doc_xml.to_string(),
            TocSyncReport {
                toc_fields_found: 0,
                toc_fields_updated: 0,
                sdt_toc_fields_updated: 0,
                entries_populated: 0,
                bookmarks_created: Vec::new(),
                dry_run: opts.dry_run,
            },
        ));
    }

    let page_breaks = compute_page_breaks(doc_xml);
    struct BookmarkAlloc {
        used_names: HashSet<String>,
        next_id: u64,
        next_toc_seq: u64,
        next_ref_seq: u64,
        para_to_bm: HashMap<usize, String>,
        created: Vec<String>,
    }
    let mut bm_alloc = BookmarkAlloc {
        used_names: index.bookmarks.iter().map(|b| b.name.clone()).collect(),
        next_id: next_bookmark_id(&index),
        next_toc_seq: 100_001,
        next_ref_seq: 100_001,
        para_to_bm: HashMap::new(),
        created: Vec::new(),
    };
    let para_bm_index = ParaBookmarkIndex::new(&index.bookmarks);
    let mut patches = PatchSet::new();

    let ensure_bookmark_for_para = |alloc: &mut BookmarkAlloc,
                                    patches: &mut PatchSet,
                                    p_idx: usize,
                                    is_toc: bool|
     -> Result<(String, usize), ReviewError> {
        let para = &index.paragraphs[p_idx];
        if let Some(existing) = alloc.para_to_bm.get(&p_idx) {
            return Ok((existing.clone(), para.span.start));
        }
        if let Some(existing) = find_existing_para_bookmark(&para_bm_index, para) {
            let owned = existing.to_string();
            alloc.para_to_bm.insert(p_idx, owned.clone());
            return Ok((owned, para.span.start));
        }
        let bm_name = if is_toc {
            loop {
                let cand = format!("_Toc{}", alloc.next_toc_seq);
                alloc.next_toc_seq += 1;
                if alloc.used_names.insert(cand.clone()) {
                    break cand;
                }
            }
        } else {
            loop {
                let cand = format!("_Ref{}", alloc.next_ref_seq);
                alloc.next_ref_seq += 1;
                if alloc.used_names.insert(cand.clone()) {
                    break cand;
                }
            }
        };
        let Some((bm_start, bm_end)) =
            para_bookmark_insert_offsets(para.span.slice(doc_xml), para.span.start)
        else {
            return Err(ReviewError::Edit(format!(
                "cannot insert bookmark on empty/malformed paragraph p{p_idx}"
            )));
        };
        let bm_id = alloc.next_id;
        alloc.next_id += 1;
        patches.insert_at(
            bm_start,
            format!(
                r#"<w:bookmarkStart w:id="{bm_id}" w:name="{}"/>"#,
                escape_xml_attr(&bm_name)
            ),
        );
        patches.insert_at(bm_end, format!(r#"<w:bookmarkEnd w:id="{bm_id}"/>"#));
        alloc.para_to_bm.insert(p_idx, bm_name.clone());
        alloc.created.push(bm_name.clone());
        Ok((bm_name, para.span.start))
    };

    let mut next_rev_id = index.revision_stats.max_id + 1;
    let mut heading_cache: Option<Vec<(usize, u8, String)>> = None;
    let mut seq_ids_by_para: Option<HashMap<usize, Vec<String>>> = None;
    let mut toc_fields_updated = 0usize;
    let mut sdt_toc_fields_updated = 0usize;
    let mut entries_populated = 0usize;

    for job in jobs {
        let f = job.field;
        let (Some(sp_idx), Some(ep_idx), Some(end_run_span)) =
            (f.para_idx, f.end_para_idx, f.end_run_span)
        else {
            continue;
        };

        let entries: Vec<TocEntryItem> = match &job.spec.target {
            TocTargetKind::Outline {
                min_level,
                max_level,
            } => {
                let all_headings = heading_cache.get_or_insert_with(|| {
                    index
                        .paragraphs
                        .iter()
                        .filter_map(|p| {
                            if p.in_textbox || excluded_paras.contains(&p.index) {
                                return None;
                            }
                            let text = p.final_text.trim();
                            if text.is_empty() {
                                return None;
                            }
                            let lvl =
                                resolve_para_toc_outline_level(doc_xml, p, styles_cat.as_ref())?;
                            Some((p.index, lvl, text.to_string()))
                        })
                        .collect()
                });
                let mut list = Vec::new();
                for (p_idx, lvl, text) in all_headings.iter() {
                    if *lvl < *min_level || *lvl > *max_level {
                        continue;
                    }
                    let (bm, off) =
                        ensure_bookmark_for_para(&mut bm_alloc, &mut patches, *p_idx, true)?;
                    let page = page_at_offset(&page_breaks, off);
                    let canonical = format!("TOC{lvl}");
                    let style_id = resolve_toc_entry_style(styles_xml, &canonical);
                    list.push(TocEntryItem {
                        text: text.clone(),
                        style_id,
                        bookmark: bm,
                        page,
                    });
                }
                list
            }
            TocTargetKind::Caption { label } => {
                let seq_map = seq_ids_by_para.get_or_insert_with(|| {
                    let mut map: HashMap<usize, Vec<String>> = HashMap::new();
                    for f in &index.fields {
                        #[cfg(test)]
                        TOC_CAPTION_FIELD_CHECKS.with(|c| c.set(c.get() + 1));
                        if !f.balanced {
                            continue;
                        }
                        if let (Some(p_idx), Some(id)) =
                            (f.para_idx, parse_seq_identifier(&f.instr_text))
                        {
                            map.entry(p_idx).or_default().push(id);
                        }
                    }
                    map
                });
                let caps = collect_caption_candidates(
                    &index,
                    styles_cat.as_ref(),
                    &excluded_paras,
                    seq_map,
                    label,
                )?;
                let style_id = resolve_toc_entry_style(styles_xml, "TableofFigures");
                let mut list = Vec::with_capacity(caps.len());
                for (p_idx, text) in caps {
                    let (bm, off) =
                        ensure_bookmark_for_para(&mut bm_alloc, &mut patches, p_idx, false)?;
                    let page = page_at_offset(&page_breaks, off);
                    list.push(TocEntryItem {
                        text,
                        style_id: style_id.clone(),
                        bookmark: bm,
                        page,
                    });
                }
                list
            }
        };

        entries_populated += entries.len();

        let p_start = &index.paragraphs[sp_idx];
        let p_end = &index.paragraphs[ep_idx];
        let raw_begin_run = f.begin_run_span.slice(doc_xml);
        let is_fld_simple = raw_begin_run.trim_start().starts_with("<w:fldSimple");
        let rewritten_instr = match &job.spec.target {
            TocTargetKind::Outline { .. } => {
                rewrite_toc_instr_flags(&f.instr_text, override_levels, None)
            }
            TocTargetKind::Caption { .. } => {
                rewrite_toc_instr_flags(&f.instr_text, None, override_label.as_deref())
            }
        };

        let (begin_to_sep_xml, end_run_xml) = if is_fld_simple {
            let instr_use = rewritten_instr.as_deref().unwrap_or(&f.instr_text);
            let instr_esc = escape_xml_text(instr_use);
            (
                format!(
                    r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve">{instr_esc}</w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r>"#
                ),
                r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#.to_string(),
            )
        } else {
            let clean_begin_run = wordx_span::strip_dirty_field_attrs(raw_begin_run)?;
            let begin_run_slice = clean_begin_run.as_deref().unwrap_or(raw_begin_run);
            let raw_end_run = &doc_xml[end_run_span.start..end_run_span.end];
            let clean_end_run = wordx_span::strip_dirty_field_attrs(raw_end_run)?;
            let end_slice = clean_end_run.as_deref().unwrap_or(raw_end_run).to_string();

            let begin_to_sep = if let Some(sep) = f.separate_run_span {
                let raw_mid = &doc_xml[f.begin_run_span.end..sep.end];
                let clean_mid = wordx_span::strip_dirty_field_attrs(raw_mid)?;
                let mid_slice = clean_mid.as_deref().unwrap_or(raw_mid);
                if let Some(ref new_instr) = rewritten_instr {
                    let sep_slice_raw = sep.slice(doc_xml);
                    let clean_sep = wordx_span::strip_dirty_field_attrs(sep_slice_raw)?;
                    let sep_slice = clean_sep.as_deref().unwrap_or(sep_slice_raw);
                    format!(
                        r#"{begin_run_slice}<w:r><w:instrText xml:space="preserve">{}</w:instrText></w:r>{sep_slice}"#,
                        escape_xml_text(new_instr)
                    )
                } else {
                    format!("{begin_run_slice}{mid_slice}")
                }
            } else {
                let raw_mid = &doc_xml[f.begin_run_span.end..end_run_span.start];
                let clean_mid = wordx_span::strip_dirty_field_attrs(raw_mid)?;
                let mid_slice = clean_mid.as_deref().unwrap_or(raw_mid);
                if let Some(ref new_instr) = rewritten_instr {
                    format!(
                        r#"{begin_run_slice}<w:r><w:instrText xml:space="preserve">{}</w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                        escape_xml_text(new_instr)
                    )
                } else {
                    format!(
                        r#"{begin_run_slice}{mid_slice}<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#
                    )
                }
            };
            (begin_to_sep, end_slice)
        };

        let prefix_slice = &doc_xml[p_start.span.start..f.begin_run_span.start];
        let suffix_slice = &doc_xml[end_run_span.end..p_end.span.end];
        let prefix_scan = scan_toc_prefix_slice(prefix_slice);
        let suffix_scan = scan_toc_suffix_slice(suffix_slice);

        let mut trailing_sects = extract_direct_ppr_sect_prs(p_end.span.slice(doc_xml));
        let mut sect_from_p_start = false;
        if trailing_sects.is_empty() && sp_idx != ep_idx {
            trailing_sects = extract_direct_ppr_sect_prs(p_start.span.slice(doc_xml));
            sect_from_p_start = !trailing_sects.is_empty();
        }
        let trailing_sect_joined = if trailing_sects.is_empty() {
            None
        } else {
            Some(trailing_sects.concat())
        };

        if !prefix_scan.has_visible && !suffix_scan.has_visible {
            let p_open = extract_p_open_tag(p_start.span.slice(doc_xml));
            let leading_markers = prefix_scan.markers.concat();
            let trailing_markers = suffix_scan.markers.concat();
            let replacement = build_toc_entries_xml(
                &begin_to_sep_xml,
                &end_run_xml,
                &entries,
                p_open,
                &leading_markers,
                &trailing_markers,
                trailing_sect_joined.as_deref(),
            );
            let span = ByteSpan {
                start: p_start.span.start,
                end: p_end.span.end,
            };
            if replacement != span.slice(doc_xml) {
                patches.replace(span, replacement);
                toc_fields_updated += 1;
                if job.in_sdt {
                    sdt_toc_fields_updated += 1;
                }
            }
        } else if entries.is_empty() && sp_idx == ep_idx {
            let span = ByteSpan {
                start: f.begin_run_span.start,
                end: end_run_span.end,
            };
            let replacement = format!(
                "{begin_to_sep_xml}<w:r><w:t>No table of contents entries found.</w:t></w:r>{end_run_xml}"
            );
            if replacement != span.slice(doc_xml) {
                patches.replace(span, replacement);
                toc_fields_updated += 1;
                if job.in_sdt {
                    sdt_toc_fields_updated += 1;
                }
            }
        } else {
            let mut replacement = String::new();
            let mut close_wrappers_xml = String::new();
            let mut reopen_wrappers_xml = String::new();
            for (wname, wopen) in prefix_scan.open_wrappers.iter().rev() {
                close_wrappers_xml.push_str(&format!("</{wname}>"));
                let _ = wopen;
            }
            for (wname, wopen) in &prefix_scan.open_wrappers {
                if wname == "w:ins" {
                    let reopened = crate::track::reopen_ins_tag_with_id(wopen, next_rev_id);
                    next_rev_id += 1;
                    reopen_wrappers_xml.push_str(&reopened);
                } else {
                    reopen_wrappers_xml.push_str(wopen);
                }
            }

            let leading_markers = if prefix_scan.has_visible {
                String::new()
            } else {
                prefix_scan.markers.concat()
            };
            let trailing_markers = if suffix_scan.has_visible {
                String::new()
            } else {
                suffix_scan.markers.concat()
            };
            let sect_for_last = if suffix_scan.has_visible {
                None
            } else {
                trailing_sect_joined.as_deref()
            };

            if prefix_scan.has_visible {
                replacement.push_str(&close_wrappers_xml);
                replacement.push_str("</w:p>");
            }
            let first_p_open = if prefix_scan.has_visible {
                "<w:p>"
            } else {
                extract_p_open_tag(p_start.span.slice(doc_xml))
            };
            replacement.push_str(&build_toc_entries_xml(
                &begin_to_sep_xml,
                &end_run_xml,
                &entries,
                first_p_open,
                &leading_markers,
                &trailing_markers,
                sect_for_last,
            ));
            if suffix_scan.has_visible {
                replacement.push_str("<w:p>");
                replacement.push_str(&reopen_wrappers_xml);
            }
            let span_start = if prefix_scan.has_visible {
                f.begin_run_span.start
            } else {
                p_start.span.start
            };
            let span_end = if suffix_scan.has_visible {
                end_run_span.end
            } else {
                p_end.span.end
            };
            let span = ByteSpan {
                start: span_start,
                end: span_end,
            };
            if replacement != span.slice(doc_xml) {
                if prefix_scan.has_visible
                    && !suffix_scan.has_visible
                    && (sp_idx == ep_idx || sect_from_p_start)
                {
                    for s_sp in collect_direct_ppr_sect_pr_spans(prefix_slice) {
                        patches.delete(ByteSpan {
                            start: p_start.span.start + s_sp.start,
                            end: p_start.span.start + s_sp.end,
                        });
                    }
                }
                patches.replace(span, replacement);
                toc_fields_updated += 1;
                if job.in_sdt {
                    sdt_toc_fields_updated += 1;
                }
            }
        }
    }

    let updated = if opts.dry_run || patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };

    Ok((
        updated,
        TocSyncReport {
            toc_fields_found,
            toc_fields_updated,
            sdt_toc_fields_updated,
            entries_populated,
            bookmarks_created: bm_alloc.created,
            dry_run: opts.dry_run,
        },
    ))
}

/// Detects unreferenced figure, table, and equation captions that have zero prose
/// cross-references and zero valid `REF`/`PAGEREF` bookmark references.
pub fn find_orphan_captions(doc_xml: &str, index: &DocumentIndex) -> Vec<OrphanCaption> {
    let default_opts = XrefOptions::default();
    let ctx = XrefScanContext::new_lossy(doc_xml, index);

    struct FigEntry {
        scope: FigureScope,
        key: (Option<String>, usize),
        label: String,
        para_idx: usize,
        sec_para: Option<usize>,
    }
    struct TblEntry {
        scope: TableScope,
        key: (Option<String>, usize),
        label: String,
        para_idx: usize,
        sec_para: Option<usize>,
    }
    struct EqEntry {
        is_supp: bool,
        key: (Option<String>, usize),
        label: String,
        para_idx: usize,
    }

    let mut fig_entries = Vec::new();
    let mut fig_has_chapter = false;
    let mut fig_has_flat = false;
    for scope in [
        FigureScope::Main,
        FigureScope::ExtendedData,
        FigureScope::Supplementary,
    ] {
        for blk in detect_figure_blocks_with_ctx(doc_xml, index, scope, &default_opts, &ctx)
            .unwrap_or_default()
        {
            let Ok(lk) = LabelKey::parse(&blk.label) else {
                continue;
            };
            if lk.chapter.is_some() {
                fig_has_chapter = true;
            } else {
                fig_has_flat = true;
            }
            let display_label = match scope {
                FigureScope::Main => format!("Figure {}", blk.label),
                FigureScope::ExtendedData => format!("Extended Data Figure {}", blk.label),
                FigureScope::Supplementary => {
                    format!(
                        "Supplementary Figure S{}",
                        blk.label.trim_start_matches(['S', 's'])
                    )
                }
            };
            fig_entries.push(FigEntry {
                scope,
                key: lk.norm_key(),
                label: display_label,
                para_idx: blk.caption_para,
                sec_para: blk.secondary_caption_para,
            });
        }
    }

    let mut tbl_entries = Vec::new();
    let mut tbl_has_chapter = false;
    let mut tbl_has_flat = false;
    for scope in [
        TableScope::Main,
        TableScope::ExtendedData,
        TableScope::Supplementary,
    ] {
        for blk in detect_table_blocks_with_ctx(doc_xml, index, scope, &default_opts, &ctx)
            .unwrap_or_default()
        {
            let Ok(lk) = LabelKey::parse(&blk.label) else {
                continue;
            };
            if lk.chapter.is_some() {
                tbl_has_chapter = true;
            } else {
                tbl_has_flat = true;
            }
            let display_label = match scope {
                TableScope::Main => format!("Table {}", blk.label),
                TableScope::ExtendedData => format!("Extended Data Table {}", blk.label),
                TableScope::Supplementary => {
                    format!(
                        "Supplementary Table S{}",
                        blk.label.trim_start_matches(['S', 's'])
                    )
                }
            };
            tbl_entries.push(TblEntry {
                scope,
                key: lk.norm_key(),
                label: display_label,
                para_idx: blk.caption_para,
                sec_para: blk.secondary_caption_para,
            });
        }
    }

    let mut eq_entries = Vec::new();
    let mut eq_has_chapter = false;
    let mut eq_has_flat = false;
    for blk in
        detect_equation_blocks_with_ctx(doc_xml, index, &default_opts, &ctx).unwrap_or_default()
    {
        let Ok(lk) = LabelKey::parse(&blk.label) else {
            continue;
        };
        if lk.chapter.is_some() {
            eq_has_chapter = true;
        } else {
            eq_has_flat = true;
        }
        let para_text = index
            .paragraphs
            .get(blk.para_idx)
            .map(|p| p.final_text.trim())
            .unwrap_or("");
        let is_supp = eq_caption_has_supp_prefix(para_text);
        let display_label = if is_supp {
            format!("Eq. (S{})", blk.label.trim_start_matches(['S', 's']))
        } else {
            format!("Eq. ({})", blk.label)
        };
        eq_entries.push(EqEntry {
            is_supp,
            key: lk.norm_key(),
            label: display_label,
            para_idx: blk.para_idx,
        });
    }

    if fig_entries.is_empty() && tbl_entries.is_empty() && eq_entries.is_empty() {
        return Vec::new();
    }

    // Map each caption paragraph (and bilingual companion) to its own key so captions
    // do not falsely satisfy themselves, while allowing mentions of *other* items inside legends.
    let mut own_fig_at_para: HashMap<usize, (FigureScope, (Option<String>, usize))> =
        HashMap::new();
    let mut own_tbl_at_para: HashMap<usize, (TableScope, (Option<String>, usize))> = HashMap::new();
    let mut own_eq_at_para: HashMap<usize, (bool, (Option<String>, usize))> = HashMap::new();

    for f in &fig_entries {
        own_fig_at_para.insert(f.para_idx, (f.scope, f.key.clone()));
        if let Some(sp) = f.sec_para {
            own_fig_at_para.insert(sp, (f.scope, f.key.clone()));
        }
    }
    for t in &tbl_entries {
        own_tbl_at_para.insert(t.para_idx, (t.scope, t.key.clone()));
        if let Some(sp) = t.sec_para {
            own_tbl_at_para.insert(sp, (t.scope, t.key.clone()));
        }
    }
    for e in &eq_entries {
        own_eq_at_para.insert(e.para_idx, (e.is_supp, e.key.clone()));
    }

    let mut referenced_figs: HashSet<(FigureScope, (Option<String>, usize))> = HashSet::new();
    let mut referenced_tbls: HashSet<(TableScope, (Option<String>, usize))> = HashSet::new();
    let mut referenced_eqs: HashSet<(bool, (Option<String>, usize))> = HashSet::new();

    // 1. Native REF / PAGEREF fields pointing to a bookmark anchored at any caption paragraph
    //    (ignoring PAGEREF/REF entries inside TOC/TOF/LOT fields or TOC gallery SDTs).
    let mut bm_para_map: HashMap<&str, Option<usize>> = HashMap::new();
    for bm in &index.bookmarks {
        bm_para_map.insert(bm.name.as_str(), bm.para_idx);
    }
    for f in &index.fields {
        if !f.balanced {
            continue;
        }
        if f.para_idx.is_some_and(|pi| ctx.para_inside_toc_field(pi)) {
            continue;
        }
        if ctx.span_inside_toc_sdt(f.full_span) {
            continue;
        }
        if let Some((_, target)) = parse_ref_target(&f.instr_text)
            && let Some(Some(target_para)) = bm_para_map.get(target.as_str())
        {
            if let Some(k) = own_fig_at_para.get(target_para) {
                referenced_figs.insert(k.clone());
            }
            if let Some(k) = own_tbl_at_para.get(target_para) {
                referenced_tbls.insert(k.clone());
            }
            if let Some(k) = own_eq_at_para.get(target_para) {
                referenced_eqs.insert(k.clone());
            }
        }
    }

    // 2. Prose cross-references across paragraphs (respecting all existing false-positive guards).
    let fig_ch_re = if fig_has_chapter {
        build_figure_prose_regex(None, true).ok()
    } else {
        None
    };
    let fig_fl_re = if fig_has_flat {
        build_figure_prose_regex(None, false).ok()
    } else {
        None
    };
    let tbl_ch_re = if tbl_has_chapter {
        build_table_prose_regex(None, true).ok()
    } else {
        None
    };
    let tbl_fl_re = if tbl_has_flat {
        build_table_prose_regex(None, false).ok()
    } else {
        None
    };
    let eq_ch_re = if eq_has_chapter {
        build_eq_prose_regex(true).ok()
    } else {
        None
    };
    let eq_fl_re = if eq_has_flat {
        build_eq_prose_regex(false).ok()
    } else {
        None
    };

    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        if ctx.para_inside_toc_field(p_idx)
            || ctx.para_starts_with_protected_field(doc_xml, index, p_idx)
        {
            continue;
        }
        let text = para.final_text.trim();
        if text.is_empty() || !text.as_bytes().iter().any(|b| b.is_ascii_digit()) {
            continue;
        }

        if let Some(ref re) = fig_ch_re {
            collect_fig_mentions(
                text,
                re,
                true,
                own_fig_at_para.get(&p_idx),
                &mut referenced_figs,
            );
        }
        if let Some(ref re) = fig_fl_re {
            collect_fig_mentions(
                text,
                re,
                false,
                own_fig_at_para.get(&p_idx),
                &mut referenced_figs,
            );
        }
        if let Some(ref re) = tbl_ch_re {
            collect_tbl_mentions(
                text,
                re,
                true,
                own_tbl_at_para.get(&p_idx),
                &mut referenced_tbls,
            );
        }
        if let Some(ref re) = tbl_fl_re {
            collect_tbl_mentions(
                text,
                re,
                false,
                own_tbl_at_para.get(&p_idx),
                &mut referenced_tbls,
            );
        }
        if let Some(re) = eq_ch_re {
            collect_eq_mentions(
                text,
                re,
                true,
                own_eq_at_para.get(&p_idx),
                &mut referenced_eqs,
            );
        }
        if let Some(re) = eq_fl_re {
            collect_eq_mentions(
                text,
                re,
                false,
                own_eq_at_para.get(&p_idx),
                &mut referenced_eqs,
            );
        }
    }

    let mut orphans = Vec::new();
    for f in fig_entries {
        if !referenced_figs.contains(&(f.scope, f.key)) {
            let snippet = index
                .paragraphs
                .get(f.para_idx)
                .map(|p| p.final_text.trim().chars().take(100).collect())
                .unwrap_or_default();
            orphans.push(OrphanCaption {
                kind: "figure".to_string(),
                label: f.label,
                para_idx: f.para_idx,
                snippet,
            });
        }
    }
    for t in tbl_entries {
        if !referenced_tbls.contains(&(t.scope, t.key)) {
            let snippet = index
                .paragraphs
                .get(t.para_idx)
                .map(|p| p.final_text.trim().chars().take(100).collect())
                .unwrap_or_default();
            orphans.push(OrphanCaption {
                kind: "table".to_string(),
                label: t.label,
                para_idx: t.para_idx,
                snippet,
            });
        }
    }
    for e in eq_entries {
        if !referenced_eqs.contains(&(e.is_supp, e.key)) {
            let snippet = extract_equation_orphan_snippet(doc_xml, index, e.para_idx, &e.label);
            orphans.push(OrphanCaption {
                kind: "equation".to_string(),
                label: e.label,
                para_idx: e.para_idx,
                snippet,
            });
        }
    }

    orphans.sort_by_key(|o| o.para_idx);
    orphans
}

fn extract_omml_mt_text(xml_slice: &str) -> String {
    let mut reader = Reader::from_str(xml_slice);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut in_mt = false;
    let mut out = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth += 1,
                "w:del" | "w:moveFrom" if fallback_depth == 0 => del_depth += 1,
                "w:txbxContent" if fallback_depth == 0 && del_depth == 0 => txbx_depth += 1,
                "m:t" if fallback_depth == 0 && del_depth == 0 && txbx_depth == 0 => in_mt = true,
                _ => {}
            },
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                "w:del" | "w:moveFrom" if fallback_depth == 0 => {
                    del_depth = del_depth.saturating_sub(1);
                }
                "w:txbxContent" if fallback_depth == 0 && del_depth == 0 => {
                    txbx_depth = txbx_depth.saturating_sub(1);
                }
                "m:t" => in_mt = false,
                _ => {}
            },
            Ok(Event::Text(ref e))
                if in_mt && fallback_depth == 0 && del_depth == 0 && txbx_depth == 0 =>
            {
                out.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(ref e))
                if in_mt && fallback_depth == 0 && del_depth == 0 && txbx_depth == 0 =>
            {
                if let Ok(decoded) = wordx_span::decode_general_ref(e) {
                    out.push_str(&decoded);
                }
            }
            _ => {}
        }
    }
    out
}

fn extract_equation_orphan_snippet(
    doc_xml: &str,
    index: &DocumentIndex,
    para_idx: usize,
    fallback_label: &str,
) -> String {
    let Some(para) = index.paragraphs.get(para_idx) else {
        return fallback_label.to_string();
    };
    let trimmed = para.final_text.trim();
    if !trimmed.is_empty() {
        return trimmed.chars().take(100).collect();
    }
    let math_text = extract_omml_mt_text(para.span.slice(doc_xml));
    let math_trimmed = math_text.trim();
    if !math_trimmed.is_empty() {
        return math_trimmed.chars().take(100).collect();
    }
    if para.in_table && para.table_idx.is_some() && para.row_idx.is_some() {
        let mut row_parts: Vec<String> = Vec::new();
        for other in &index.paragraphs {
            if other.table_idx == para.table_idx && other.row_idx == para.row_idx {
                let t = other.final_text.trim();
                if !t.is_empty() {
                    row_parts.push(t.to_string());
                } else if other.has_math {
                    let mt = extract_omml_mt_text(other.span.slice(doc_xml));
                    let mt_trimmed = mt.trim();
                    if !mt_trimmed.is_empty() {
                        row_parts.push(mt_trimmed.to_string());
                    }
                }
            }
        }
        let joined = row_parts.join(" ");
        let joined_trimmed = joined.trim();
        if !joined_trimmed.is_empty() {
            return joined_trimmed.chars().take(100).collect();
        }
    }
    fallback_label.to_string()
}

fn eq_caption_has_supp_prefix(trimmed: &str) -> bool {
    static SUPP_EQ_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = SUPP_EQ_RE
        .get_or_init(|| {
            Regex::new(r"(?:^(?:(?i:Equations?|Eqns?\.?|Eqs?\.?)|公式|方程|等式|式)\s*[\(（]?|#[（\(])[Ss](?:[A-Za-z]+\d+|\d+)").ok()
        })
        .as_ref()
    else {
        return false;
    };
    re.is_match(trimmed)
}

fn extract_norm_keys_from_expr(expr: &str, chapter_mode: bool) -> Vec<(Option<String>, usize)> {
    let trimmed = expr.trim();
    if chapter_mode {
        static CH_TOKEN_RE: OnceLock<Option<Regex>> = OnceLock::new();
        let Some(re) = CH_TOKEN_RE
            .get_or_init(|| {
                Regex::new(r"[Ss]?([A-Za-z]+|\d+)([-–\u{2010}\u{2011}\u{2212}\.])(\d+)\s*(?:[–~～\-]|至|到|\bto\b)\s*[Ss]?([A-Za-z]+|\d+)([-–\u{2010}\u{2011}\u{2212}\.])(\d+)|[Ss]?([A-Za-z]+|\d+)([-–\u{2010}\u{2011}\u{2212}\.])(\d+)").ok()
            })
            .as_ref()
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for caps in re.captures_iter(trimmed) {
            if let (Some(c1), Some(s1), Some(c2), Some(s2)) =
                (caps.get(1), caps.get(3), caps.get(4), caps.get(6))
            {
                let ch1 = c1.as_str().to_ascii_uppercase();
                let ch2 = c2.as_str().to_ascii_uppercase();
                if let (Ok(n1), Ok(n2)) =
                    (s1.as_str().parse::<usize>(), s2.as_str().parse::<usize>())
                {
                    if ch1 == ch2 && n1 <= n2 && n2 - n1 <= 100 {
                        for n in n1..=n2 {
                            out.push((Some(ch1.clone()), n));
                        }
                    } else {
                        out.push((Some(ch1), n1));
                        out.push((Some(ch2), n2));
                    }
                }
            } else if let (Some(c), Some(s)) = (caps.get(7), caps.get(9))
                && let Ok(n) = s.as_str().parse::<usize>()
            {
                out.push((Some(c.as_str().to_ascii_uppercase()), n));
            }
        }
        return out;
    }

    static FL_TOKEN_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = FL_TOKEN_RE
        .get_or_init(|| {
            Regex::new(r"[Ss]?(\d+)\s*(?:[–~～\-]|至|到|\bto\b)\s*[Ss]?(\d+)|[Ss]?(\d+)").ok()
        })
        .as_ref()
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for caps in re.captures_iter(trimmed) {
        if let (Some(a), Some(b)) = (caps.get(1), caps.get(2)) {
            if let (Ok(start), Ok(end)) = (a.as_str().parse::<usize>(), b.as_str().parse::<usize>())
            {
                if start <= end && end - start <= 100 {
                    for n in start..=end {
                        out.push((None, n));
                    }
                } else {
                    out.push((None, start));
                    out.push((None, end));
                }
            }
        } else if let Some(n_m) = caps.get(3)
            && let Ok(n) = n_m.as_str().parse::<usize>()
        {
            out.push((None, n));
        }
    }
    out
}

fn collect_fig_mentions(
    text: &str,
    re: &Regex,
    chapter_mode: bool,
    own_key: Option<&(FigureScope, (Option<String>, usize))>,
    out: &mut HashSet<(FigureScope, (Option<String>, usize))>,
) {
    for caps in re.captures_iter(text) {
        let (Some(full), Some(fig_m), Some(num_m)) = (caps.get(0), caps.get(2), caps.get(4)) else {
            continue;
        };
        let extra_prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let fig_word = fig_m.as_str();
        let num_expr = num_m.as_str();

        if is_cjk_prefix_char(fig_word) {
            if fig_word == "图"
                && has_bad_prev_cjk(text, full.start(), extra_prefix, BAD_PREV_CHARS_TU)
            {
                continue;
            }
        } else if extra_prefix.is_empty() && !has_english_word_boundary(text, full.start()) {
            continue;
        }
        if followed_by_file_ext(&text[full.end()..]) {
            continue;
        }
        let s_marker = if num_expr.starts_with('S') || num_expr.starts_with('s') {
            "S"
        } else {
            ""
        };
        let scope = scope_of_fig_prefix(extra_prefix, s_marker);
        for key in extract_norm_keys_from_expr(num_expr, chapter_mode) {
            let entry = (scope, key);
            if own_key != Some(&entry) {
                out.insert(entry);
            }
        }
    }
}

fn collect_tbl_mentions(
    text: &str,
    re: &Regex,
    chapter_mode: bool,
    own_key: Option<&(TableScope, (Option<String>, usize))>,
    out: &mut HashSet<(TableScope, (Option<String>, usize))>,
) {
    for caps in re.captures_iter(text) {
        let (Some(full), Some(tbl_m), Some(num_m)) = (caps.get(0), caps.get(2), caps.get(4)) else {
            continue;
        };
        let extra_prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let tbl_word = tbl_m.as_str();
        let num_expr = num_m.as_str();

        if is_cjk_prefix_char(tbl_word) {
            if tbl_word == "表"
                && has_bad_prev_cjk(text, full.start(), extra_prefix, BAD_PREV_CHARS_BIAO)
            {
                continue;
            }
        } else if extra_prefix.is_empty() && !has_english_word_boundary(text, full.start()) {
            continue;
        }
        if followed_by_file_ext(&text[full.end()..]) {
            continue;
        }
        let s_marker = if num_expr.starts_with('S') || num_expr.starts_with('s') {
            "S"
        } else {
            ""
        };
        let scope = scope_of_table_prefix(extra_prefix, s_marker);
        for key in extract_norm_keys_from_expr(num_expr, chapter_mode) {
            let entry = (scope, key);
            if own_key != Some(&entry) {
                out.insert(entry);
            }
        }
    }
}

fn collect_eq_mentions(
    text: &str,
    re: &Regex,
    chapter_mode: bool,
    own_key: Option<&(bool, (Option<String>, usize))>,
    out: &mut HashSet<(bool, (Option<String>, usize))>,
) {
    for caps in re.captures_iter(text) {
        let (Some(full), Some(eq_m), Some(num_m)) = (caps.get(0), caps.get(1), caps.get(3)) else {
            continue;
        };
        let eq_word = eq_m.as_str();
        let num_expr = num_m.as_str();

        if is_cjk_prefix_char(eq_word) {
            if eq_word == "式" && has_bad_prev_cjk(text, full.start(), "", BAD_PREV_CHARS_SHI) {
                continue;
            }
        } else if !has_english_word_boundary(text, full.start()) {
            continue;
        }
        let trimmed_expr = num_expr.trim().trim_start_matches(['(', '（']);
        let is_supp = trimmed_expr.starts_with('S') || trimmed_expr.starts_with('s');
        for key in extract_norm_keys_from_expr(num_expr, chapter_mode) {
            let entry = (is_supp, key);
            if own_key != Some(&entry) {
                out.insert(entry);
            }
        }
    }
}

fn attr_is_falsy(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for a in e.attributes().flatten() {
        let key = a.key.as_ref();
        if key == "w:val" || key == "val" {
            let t = a.value.trim();
            return t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("off");
        }
    }
    false
}

fn attr_str_val(e: &quick_xml::events::BytesStart<'_>, keys: &[&str]) -> Option<String> {
    for a in e.attributes().flatten() {
        if keys.contains(&a.key.as_ref()) {
            return Some(a.value.to_string());
        }
    }
    None
}

struct PageBreakScanState {
    in_p: bool,
    para_count: usize,
    para_open_end: usize,
    para_content_seen: bool,
    in_ppr: bool,
    in_para_sect_pr: bool,
    para_has_sect_pr: bool,
    para_sect_continuous: bool,
    para_sect_parity: u8, // 0 = nextPage, 1 = oddPage, 2 = evenPage
    in_w_t: bool,
    cur_page: usize,
    just_broke_explicit: bool,
    breaks: Vec<(usize, usize)>,
}

impl PageBreakScanState {
    fn new() -> Self {
        Self {
            in_p: false,
            para_count: 0,
            para_open_end: 0,
            para_content_seen: false,
            in_ppr: false,
            in_para_sect_pr: false,
            para_has_sect_pr: false,
            para_sect_continuous: false,
            para_sect_parity: 0,
            in_w_t: false,
            cur_page: 1,
            just_broke_explicit: false,
            breaks: Vec::new(),
        }
    }

    #[inline]
    fn handle_common_elem(
        &mut self,
        nb: &str,
        e: &quick_xml::events::BytesStart<'_>,
        buf_pos: usize,
    ) {
        match nb {
            "w:pageBreakBefore"
                if self.in_p && self.in_ppr && !self.in_para_sect_pr && self.para_count > 1 =>
            {
                if !attr_is_falsy(e) {
                    self.cur_page += 1;
                    self.just_broke_explicit = true;
                    self.breaks.push((self.para_open_end, self.cur_page));
                }
            }
            "w:type" if self.in_para_sect_pr => {
                if let Some(val) = attr_str_val(e, &["w:val", "val"]) {
                    if val.eq_ignore_ascii_case("continuous")
                        || val.eq_ignore_ascii_case("nextColumn")
                    {
                        self.para_sect_continuous = true;
                    } else if val.eq_ignore_ascii_case("oddPage") {
                        self.para_sect_parity = 1;
                    } else if val.eq_ignore_ascii_case("evenPage") {
                        self.para_sect_parity = 2;
                    }
                }
            }
            "w:br" => {
                if attr_str_val(e, &["w:type", "type"])
                    .is_some_and(|v| v.eq_ignore_ascii_case("page"))
                {
                    self.cur_page += 1;
                    self.just_broke_explicit = true;
                    self.breaks.push((buf_pos, self.cur_page));
                }
            }
            "w:lastRenderedPageBreak" => {
                if self.just_broke_explicit {
                    self.just_broke_explicit = false;
                } else {
                    self.cur_page += 1;
                    let pos = if self.in_p && !self.para_content_seen {
                        self.para_open_end
                    } else {
                        buf_pos
                    };
                    self.breaks.push((pos, self.cur_page));
                }
            }
            "w:drawing" | "w:pict" => {
                self.para_content_seen = true;
                self.just_broke_explicit = false;
            }
            _ => {}
        }
    }
}

fn compute_page_breaks(doc_xml: &str) -> Vec<(usize, usize)> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut sect_pr_change_depth = 0usize;
    let mut st = PageBreakScanState::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let name = e.name();
                let nb = name.as_ref();
                if nb == "mc:Fallback" {
                    fallback_depth += 1;
                } else if matches!(nb, "w:del" | "w:moveFrom") && fallback_depth == 0 {
                    del_depth += 1;
                } else if nb == "w:txbxContent" && fallback_depth == 0 && del_depth == 0 {
                    txbx_depth += 1;
                } else if nb == "w:pPrChange"
                    && fallback_depth == 0
                    && del_depth == 0
                    && txbx_depth == 0
                {
                    ppr_change_depth += 1;
                } else if nb == "w:sectPrChange"
                    && fallback_depth == 0
                    && del_depth == 0
                    && txbx_depth == 0
                {
                    sect_pr_change_depth += 1;
                } else if fallback_depth == 0
                    && del_depth == 0
                    && txbx_depth == 0
                    && ppr_change_depth == 0
                    && sect_pr_change_depth == 0
                {
                    match nb {
                        "w:p" => {
                            st.in_p = true;
                            st.para_count += 1;
                            st.para_open_end = reader.buffer_position() as usize;
                            st.para_content_seen = false;
                            st.in_ppr = false;
                            st.in_para_sect_pr = false;
                            st.para_has_sect_pr = false;
                            st.para_sect_continuous = false;
                            st.para_sect_parity = 0;
                        }
                        "w:pPr" if st.in_p => st.in_ppr = true,
                        "w:sectPr" if st.in_p && st.in_ppr => {
                            st.in_para_sect_pr = true;
                            st.para_has_sect_pr = true;
                        }
                        "w:t" if st.in_p => st.in_w_t = true,
                        _ => st.handle_common_elem(nb, e, reader.buffer_position() as usize),
                    }
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth == 0
                    && del_depth == 0
                    && txbx_depth == 0
                    && ppr_change_depth == 0
                    && sect_pr_change_depth == 0
                {
                    let name = e.name();
                    let nb = name.as_ref();
                    if nb == "w:p" {
                        st.para_count += 1;
                    } else {
                        st.handle_common_elem(nb, e, reader.buffer_position() as usize);
                    }
                }
            }
            Ok(Event::Text(ref t)) => {
                if fallback_depth == 0
                    && del_depth == 0
                    && txbx_depth == 0
                    && ppr_change_depth == 0
                    && sect_pr_change_depth == 0
                    && st.in_w_t
                    && !t.as_ref().bytes().all(|b| b.is_ascii_whitespace())
                {
                    st.para_content_seen = true;
                    st.just_broke_explicit = false;
                }
            }
            Ok(Event::GeneralRef(_)) => {
                if fallback_depth == 0
                    && del_depth == 0
                    && txbx_depth == 0
                    && ppr_change_depth == 0
                    && sect_pr_change_depth == 0
                    && st.in_w_t
                {
                    st.para_content_seen = true;
                    st.just_broke_explicit = false;
                }
            }
            Ok(Event::End(ref e)) => {
                let name = e.name();
                let nb = name.as_ref();
                if nb == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if matches!(nb, "w:del" | "w:moveFrom") && fallback_depth == 0 {
                    del_depth = del_depth.saturating_sub(1);
                } else if nb == "w:txbxContent" && fallback_depth == 0 && del_depth == 0 {
                    txbx_depth = txbx_depth.saturating_sub(1);
                } else if nb == "w:pPrChange"
                    && fallback_depth == 0
                    && del_depth == 0
                    && txbx_depth == 0
                {
                    ppr_change_depth = ppr_change_depth.saturating_sub(1);
                } else if nb == "w:sectPrChange"
                    && fallback_depth == 0
                    && del_depth == 0
                    && txbx_depth == 0
                {
                    sect_pr_change_depth = sect_pr_change_depth.saturating_sub(1);
                } else if fallback_depth == 0
                    && del_depth == 0
                    && txbx_depth == 0
                    && ppr_change_depth == 0
                    && sect_pr_change_depth == 0
                {
                    match nb {
                        "w:t" => st.in_w_t = false,
                        "w:sectPr" if st.in_p => st.in_para_sect_pr = false,
                        "w:pPr" if st.in_p => st.in_ppr = false,
                        "w:p" if st.in_p => {
                            if st.para_has_sect_pr && !st.para_sect_continuous {
                                st.cur_page += match st.para_sect_parity {
                                    1 if st.cur_page % 2 == 1 => 2,
                                    2 if st.cur_page.is_multiple_of(2) => 2,
                                    _ => 1,
                                };
                                st.just_broke_explicit = true;
                                st.breaks
                                    .push((reader.buffer_position() as usize, st.cur_page));
                            }
                            st.in_p = false;
                            st.in_ppr = false;
                            st.in_para_sect_pr = false;
                            st.para_has_sect_pr = false;
                        }
                        _ => {}
                    }
                }
            }
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    st.breaks
}

fn page_at_offset(breaks: &[(usize, usize)], offset: usize) -> usize {
    let idx = breaks.partition_point(|&(off, _)| off <= offset);
    if idx == 0 { 1 } else { breaks[idx - 1].1 }
}

// ---------------------------------------------------------------------------
// Shared XML / cluster / field helpers
// ---------------------------------------------------------------------------

fn next_bookmark_id(index: &DocumentIndex) -> u64 {
    index
        .bookmarks
        .iter()
        .filter_map(|b| b.id.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
        + 1
}

#[inline]
fn apply_patches_or_keep(doc_xml: &str, patches: PatchSet) -> Result<String, ReviewError> {
    if patches.is_empty() {
        Ok(doc_xml.to_string())
    } else {
        Ok(patches.apply(doc_xml)?)
    }
}

#[inline]
fn push_cluster_replacement_edit(
    local_edits: &mut Vec<(usize, usize, String, String)>,
    full_start: usize,
    full_end: usize,
    full_text: &str,
    replacement: String,
) {
    if replacement != full_text {
        local_edits.push((full_start, full_end, full_text.to_string(), replacement));
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_cluster_renumber_edits(
    cluster: &EditableCluster,
    base_run_style: &wordx_span::RunStyle,
    p_idx: usize,
    local_edits: &[(usize, usize, String, String)],
    track_changes: bool,
    tb: &mut TrackChangeBuilder,
    changes: &mut Vec<RenumberEdit>,
    modified_paras: &mut BTreeSet<usize>,
    patches: &mut PatchSet,
) -> Result<(), ReviewError> {
    if local_edits.is_empty() {
        return Ok(());
    }
    for (_, _, before, after) in local_edits {
        changes.push(RenumberEdit {
            para_index: p_idx,
            before: before.clone(),
            after: after.clone(),
        });
        modified_paras.insert(p_idx);
    }
    let (patch_span, replacement_xml) = build_cluster_edit_replacement(
        cluster,
        &cluster_base_rpr(cluster, base_run_style),
        local_edits,
        track_changes,
        tb,
    )?;
    patches.replace(patch_span, replacement_xml);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn update_caption_seq_and_ref_fields(
    doc_xml: &str,
    index: &DocumentIndex,
    seq_to_new: &HashMap<usize, LabelKey>,
    bm_to_new: &HashMap<String, LabelKey>,
    bm_names: &HashSet<&str>,
    scope_bm_prefix: &str,
    mode: NumberingMode,
    patches: &mut PatchSet,
    modified_paras: &mut BTreeSet<usize>,
    dangling_refs: &mut Vec<DanglingRef>,
) -> usize {
    let mut native_xrefs_updated = 0usize;
    for f in &index.fields {
        if !f.balanced {
            continue;
        }
        if let Some(new_lbl) = seq_to_new.get(&f.index) {
            let new_disp = new_lbl.seq.to_string();
            if f.display_text.trim() != new_disp
                && let Some((span, xml)) = build_field_display_replacement(doc_xml, f, &new_disp)
            {
                patches.replace(span, xml);
                native_xrefs_updated += 1;
                if let Some(pi) = f.para_idx {
                    modified_paras.insert(pi);
                }
            }
        } else if let Some((kind, target)) = parse_ref_target(&f.instr_text)
            && kind == "REF"
        {
            if let Some(new_lbl) = bm_to_new.get(&target) {
                let new_disp = format_label_for_display_change(&f.display_text, new_lbl, mode);
                if new_disp != f.display_text
                    && let Some((span, xml)) =
                        build_field_display_replacement(doc_xml, f, &new_disp)
                {
                    patches.replace(span, xml);
                    native_xrefs_updated += 1;
                    if let Some(pi) = f.para_idx {
                        modified_paras.insert(pi);
                    }
                }
            } else if !bm_names.contains(target.as_str()) && target.starts_with(scope_bm_prefix) {
                dangling_refs.push(DanglingRef {
                    para_index: f.para_idx.unwrap_or(0),
                    text: f.display_text.trim().to_string(),
                    missing_number: None,
                    reason: format!("bookmark '{target}' no longer exists"),
                });
            }
        }
    }
    native_xrefs_updated
}

struct CaptionBlockRef<'a> {
    caption_para: usize,
    secondary_caption_para: Option<usize>,
    bookmark_name: Option<&'a str>,
    seq_field_idx: Option<usize>,
}

#[derive(Clone, Copy)]
enum LinkTargetKind {
    Figure(FigureScope),
    Table(TableScope),
}

impl LinkTargetKind {
    fn seq_identifier(self) -> &'static str {
        match self {
            Self::Figure(s) => s.seq_identifier(),
            Self::Table(s) => s.seq_identifier(),
        }
    }

    fn bookmark_name(self, key: &LabelKey) -> String {
        match self {
            Self::Figure(s) => s.bookmark_name(key),
            Self::Table(s) => s.bookmark_name(key),
        }
    }

    fn bad_prev_char_and_set(self) -> (&'static str, &'static [char]) {
        match self {
            Self::Figure(_) => ("图", BAD_PREV_CHARS_TU),
            Self::Table(_) => ("表", BAD_PREV_CHARS_BIAO),
        }
    }

    fn matches_prefix_scope(self, extra: &str, s_prefix: &str) -> bool {
        match self {
            Self::Figure(expected) => scope_of_fig_prefix(extra, s_prefix) == expected,
            Self::Table(expected) => scope_of_table_prefix(extra, s_prefix) == expected,
        }
    }

    fn scope_bm_prefix(self) -> &'static str {
        match self {
            Self::Figure(FigureScope::Main) => "_RefWordxFig",
            Self::Figure(FigureScope::ExtendedData) => "_RefWordxEDFig",
            Self::Figure(FigureScope::Supplementary) => "_RefWordxSuppFig",
            Self::Table(TableScope::Main) => "_RefWordxTbl",
            Self::Table(TableScope::ExtendedData) => "_RefWordxEDTbl",
            Self::Table(TableScope::Supplementary) => "_RefWordxSuppTbl",
        }
    }

    fn entity_kind(self) -> &'static str {
        match self {
            Self::Figure(_) => "figure",
            Self::Table(_) => "table",
        }
    }

    fn adjust_word_plurality(self, word: &str, new_expr: &str) -> String {
        match self {
            Self::Figure(_) => adjust_fig_word_plurality(word, new_expr),
            Self::Table(_) => adjust_table_word_plurality(word, new_expr),
        }
    }
}

#[derive(Clone, Copy)]
struct CaptionDomain {
    target: LinkTargetKind,
    build_caption_regex: fn(Option<&str>) -> Result<CachedRegex, ReviewError>,
    build_prose_regex: fn(Option<&str>, bool) -> Result<CachedRegex, ReviewError>,
    build_single_link_regex: fn(Option<&str>, bool) -> Result<CachedRegex, ReviewError>,
}

struct DetectedCaptionBlock {
    label: String,
    span: ByteSpan,
    caption_para: usize,
    secondary_caption_para: Option<usize>,
    bookmark_name: Option<String>,
    seq_field_idx: Option<usize>,
}

impl DetectedCaptionBlock {
    fn as_block_ref(&self) -> CaptionBlockRef<'_> {
        CaptionBlockRef {
            caption_para: self.caption_para,
            secondary_caption_para: self.secondary_caption_para,
            bookmark_name: self.bookmark_name.as_deref(),
            seq_field_idx: self.seq_field_idx,
        }
    }
}

struct CaptionSyncOutcome {
    numbering_mode: String,
    blocks_detected: usize,
    number_mapping: Vec<(usize, usize)>,
    label_mapping: Vec<(String, String)>,
    replacements: usize,
    paragraphs_modified: usize,
    changes: Vec<RenumberEdit>,
    dangling_refs: Vec<DanglingRef>,
    native_xrefs_updated: usize,
}

impl CaptionSyncOutcome {
    fn into_figure_report(self, scope: FigureScope) -> FigureSyncReport {
        FigureSyncReport {
            scope,
            numbering_mode: self.numbering_mode,
            figures_detected: self.blocks_detected,
            number_mapping: self.number_mapping,
            label_mapping: self.label_mapping,
            replacements: self.replacements,
            paragraphs_modified: self.paragraphs_modified,
            changes: self.changes,
            dangling_refs: self.dangling_refs,
            native_xrefs_updated: self.native_xrefs_updated,
        }
    }

    fn into_table_report(self, scope: TableScope) -> TableSyncReport {
        TableSyncReport {
            scope,
            numbering_mode: self.numbering_mode,
            tables_detected: self.blocks_detected,
            number_mapping: self.number_mapping,
            label_mapping: self.label_mapping,
            replacements: self.replacements,
            paragraphs_modified: self.paragraphs_modified,
            changes: self.changes,
            dangling_refs: self.dangling_refs,
            native_xrefs_updated: self.native_xrefs_updated,
        }
    }
}

struct CaptionReorderOutcome {
    deleted: Vec<usize>,
    deleted_labels: Vec<String>,
    physical_order_before: Vec<usize>,
    physical_labels_before: Vec<String>,
    sync: CaptionSyncOutcome,
}

impl CaptionReorderOutcome {
    fn into_figure_report(self, scope: FigureScope) -> FigureReorderReport {
        FigureReorderReport {
            scope,
            deleted: self.deleted,
            deleted_labels: self.deleted_labels,
            physical_order_before: self.physical_order_before,
            physical_labels_before: self.physical_labels_before,
            sync: self.sync.into_figure_report(scope),
        }
    }

    fn into_table_report(self, scope: TableScope) -> TableReorderReport {
        TableReorderReport {
            scope,
            deleted: self.deleted,
            deleted_labels: self.deleted_labels,
            physical_order_before: self.physical_order_before,
            physical_labels_before: self.physical_labels_before,
            sync: self.sync.into_table_report(scope),
        }
    }
}

#[derive(Default)]
struct CaptionLinkOutcome {
    captions_linked: usize,
    prose_refs_linked: usize,
    bookmarks_created: Vec<String>,
}

impl CaptionLinkOutcome {
    fn into_figure_report(self, scope: FigureScope) -> LinkXrefReport {
        LinkXrefReport {
            scope,
            captions_linked: self.captions_linked,
            prose_refs_linked: self.prose_refs_linked,
            bookmarks_created: self.bookmarks_created,
        }
    }

    fn into_table_report(self, scope: TableScope) -> LinkTableXrefReport {
        LinkTableXrefReport {
            scope,
            captions_linked: self.captions_linked,
            prose_refs_linked: self.prose_refs_linked,
            bookmarks_created: self.bookmarks_created,
        }
    }
}

impl CaptionDomain {
    const fn figure(scope: FigureScope) -> Self {
        Self {
            target: LinkTargetKind::Figure(scope),
            build_caption_regex: build_figure_caption_regex,
            build_prose_regex: build_figure_prose_regex,
            build_single_link_regex: build_figure_single_link_regex,
        }
    }

    const fn table(scope: TableScope) -> Self {
        Self {
            target: LinkTargetKind::Table(scope),
            build_caption_regex: build_table_caption_regex,
            build_prose_regex: build_table_prose_regex,
            build_single_link_regex: build_table_single_link_regex,
        }
    }

    fn empty_blocks_error(self) -> ReviewError {
        match self.target {
            LinkTargetKind::Figure(scope) => {
                ReviewError::Edit(format!("no {scope:?} figure blocks detected in document"))
            }
            LinkTargetKind::Table(scope) => {
                ReviewError::Edit(format!("no {scope:?} table blocks detected in document"))
            }
        }
    }

    fn detect_blocks(
        self,
        doc_xml: &str,
        index: &DocumentIndex,
        xref_opts: &XrefOptions,
    ) -> Result<Vec<DetectedCaptionBlock>, ReviewError> {
        match self.target {
            LinkTargetKind::Figure(scope) => {
                detect_figure_blocks_with_opts(doc_xml, index, scope, xref_opts).map(|blocks| {
                    blocks
                        .into_iter()
                        .map(|b| DetectedCaptionBlock {
                            label: b.label,
                            span: b.span,
                            caption_para: b.caption_para,
                            secondary_caption_para: b.secondary_caption_para,
                            bookmark_name: b.bookmark_name,
                            seq_field_idx: b.seq_field_idx,
                        })
                        .collect()
                })
            }
            LinkTargetKind::Table(scope) => {
                detect_table_blocks_with_opts(doc_xml, index, scope, xref_opts).map(|blocks| {
                    blocks
                        .into_iter()
                        .map(|b| DetectedCaptionBlock {
                            label: b.label,
                            span: b.span,
                            caption_para: b.caption_para,
                            secondary_caption_para: b.secondary_caption_para,
                            bookmark_name: b.bookmark_name,
                            seq_field_idx: b.seq_field_idx,
                        })
                        .collect()
                })
            }
        }
    }
}

fn sync_caption_domain_auto_with_opts(
    doc_xml: &str,
    domain: CaptionDomain,
    opts: &EditOptions,
    xref_opts: &XrefOptions,
) -> Result<(String, CaptionSyncOutcome), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let blocks = domain.detect_blocks(doc_xml, &index, xref_opts)?;
    let parsed_labels: Vec<LabelKey> = blocks
        .iter()
        .filter_map(|b| LabelKey::parse(&b.label).ok())
        .collect();
    let mode = resolve_numbering_mode(xref_opts.numbering, &parsed_labels);
    let (id_map, mapping_pairs, label_pairs) = compute_group_mapping(&parsed_labels, mode);

    let (final_xml, changes, dangling_refs, paragraphs_modified, native_xrefs_updated) =
        if blocks.is_empty() {
            let (after_native, native_rep) = sync_native_xrefs(doc_xml)?;
            let updated = native_rep.seq_updated + native_rep.ref_updated;
            let working_xml = if updated > 0 {
                after_native
            } else {
                doc_xml.to_string()
            };
            (working_xml, Vec::new(), native_rep.broken_refs, 0, updated)
        } else {
            let ref_re = (domain.build_prose_regex)(
                xref_opts.custom_label.as_deref(),
                mode == NumberingMode::Chapter,
            )?;
            let block_refs: Vec<CaptionBlockRef<'_>> = blocks
                .iter()
                .map(DetectedCaptionBlock::as_block_ref)
                .collect();
            sync_fig_or_table_mentions(
                doc_xml,
                &index,
                &block_refs,
                &parsed_labels,
                &id_map,
                mode,
                domain.target,
                &ref_re,
                opts,
            )?
        };

    Ok((
        final_xml,
        CaptionSyncOutcome {
            numbering_mode: mode.as_str().to_string(),
            blocks_detected: blocks.len(),
            number_mapping: mapping_pairs,
            label_mapping: label_pairs,
            replacements: changes.len(),
            paragraphs_modified,
            changes,
            dangling_refs,
            native_xrefs_updated,
        },
    ))
}

fn reorder_caption_domain_by_label(
    doc_xml: &str,
    domain: CaptionDomain,
    new_order: Option<&[String]>,
    delete_labels: &[String],
    opts: &EditOptions,
    xref_opts: &XrefOptions,
) -> Result<(String, CaptionReorderOutcome), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let blocks = domain.detect_blocks(doc_xml, &index, xref_opts)?;
    if blocks.is_empty() {
        return Err(domain.empty_blocks_error());
    }

    let items: Vec<(LabelKey, ByteSpan)> = blocks
        .iter()
        .filter_map(|b| LabelKey::parse(&b.label).ok().map(|k| (k, b.span)))
        .collect();
    let (reordered_xml, deleted, deleted_labels, physical_order_before, physical_labels_before) =
        apply_block_reorder_by_label(
            doc_xml,
            domain.target.entity_kind(),
            &items,
            new_order,
            delete_labels,
            xref_opts.chapter.as_deref(),
        )?;

    let (synced_xml, sync) =
        sync_caption_domain_auto_with_opts(&reordered_xml, domain, opts, xref_opts)?;

    Ok((
        synced_xml,
        CaptionReorderOutcome {
            deleted,
            deleted_labels,
            physical_order_before,
            physical_labels_before,
            sync,
        },
    ))
}

fn link_caption_domain_xrefs_with_opts(
    doc_xml: &str,
    domain: CaptionDomain,
    xref_opts: &XrefOptions,
) -> Result<(String, CaptionLinkOutcome), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let blocks = domain.detect_blocks(doc_xml, &index, xref_opts)?;
    if blocks.is_empty() {
        return Ok((doc_xml.to_string(), CaptionLinkOutcome::default()));
    }

    let parsed_labels: Vec<LabelKey> = blocks
        .iter()
        .filter_map(|b| LabelKey::parse(&b.label).ok())
        .collect();
    let mode = resolve_numbering_mode(xref_opts.numbering, &parsed_labels);

    let cap_re = (domain.build_caption_regex)(xref_opts.custom_label.as_deref())?;
    let prose_single_re = (domain.build_single_link_regex)(
        xref_opts.custom_label.as_deref(),
        mode == NumberingMode::Chapter,
    )?;
    let block_refs: Vec<CaptionBlockRef<'_>> = blocks
        .iter()
        .map(DetectedCaptionBlock::as_block_ref)
        .collect();
    let (updated, captions_linked, prose_refs_linked, bookmarks_created) = link_caption_xrefs_core(
        doc_xml,
        &index,
        &block_refs,
        &parsed_labels,
        domain.target,
        &cap_re,
        &prose_single_re,
    )?;

    Ok((
        updated,
        CaptionLinkOutcome {
            captions_linked,
            prose_refs_linked,
            bookmarks_created,
        },
    ))
}

#[allow(clippy::too_many_arguments)]
fn sync_fig_or_table_mentions(
    doc_xml: &str,
    index: &DocumentIndex,
    blocks: &[CaptionBlockRef<'_>],
    parsed_labels: &[LabelKey],
    id_map: &HashMap<(Option<String>, usize), LabelKey>,
    mode: NumberingMode,
    kind: LinkTargetKind,
    ref_re: &Regex,
    opts: &EditOptions,
) -> Result<(String, Vec<RenumberEdit>, Vec<DanglingRef>, usize, usize), ReviewError> {
    let mut tb = TrackChangeBuilder::new(
        &opts.author,
        opts.resolved_date(),
        index.revision_stats.max_id,
    );
    let mut patches = PatchSet::new();
    let mut changes = Vec::new();
    let mut dangling_refs = Vec::new();
    let mut modified_paras = BTreeSet::new();

    let mut seq_to_new: HashMap<usize, LabelKey> = HashMap::new();
    let mut bm_to_new: HashMap<String, LabelKey> = HashMap::new();
    for (blk, old_lbl) in blocks.iter().zip(parsed_labels.iter()) {
        if let Some(new_lbl) = id_map.get(&old_lbl.norm_key()) {
            if let Some(fi) = blk.seq_field_idx {
                seq_to_new.insert(fi, new_lbl.clone());
            }
            if let Some(bm) = blk.bookmark_name {
                bm_to_new.insert(bm.to_string(), new_lbl.clone());
            }
        }
    }

    let bm_names: HashSet<&str> = index.bookmarks.iter().map(|b| b.name.as_str()).collect();
    let native_xrefs_updated = update_caption_seq_and_ref_fields(
        doc_xml,
        index,
        &seq_to_new,
        &bm_to_new,
        &bm_names,
        kind.scope_bm_prefix(),
        mode,
        &mut patches,
        &mut modified_paras,
        &mut dangling_refs,
    );

    let (bad_core, bad_prev_chars) = kind.bad_prev_char_and_set();
    let entity_kind = kind.entity_kind();

    let toc_para_flags = build_toc_para_flags(index);
    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        if toc_para_flags.get(p_idx).copied().unwrap_or(false) {
            continue;
        }
        let final_text = para.final_text.trim();
        if final_text.is_empty()
            || !final_text.as_bytes().iter().any(|b| b.is_ascii_digit())
            || !ref_re.is_match(final_text)
        {
            continue;
        }
        let style = extract_para_style_template(para.span.slice(doc_xml));
        let clusters = extract_editable_clusters_with_context(
            doc_xml,
            para.span,
            false,
            index.incoming_complex_fields(para.span.start),
        )?;

        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_edits: Vec<(usize, usize, String, String)> = Vec::new();

            for caps in ref_re.captures_iter(hay) {
                let (Some(full), Some(kw_m), Some(space_m), Some(num_m)) =
                    (caps.get(0), caps.get(2), caps.get(3), caps.get(4))
                else {
                    continue;
                };
                let extra_prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                let kw = kw_m.as_str();
                let space = space_m.as_str();
                let num_expr = num_m.as_str();

                if is_cjk_prefix_char(kw) {
                    if kw == bad_core
                        && has_bad_prev_cjk(hay, full.start(), extra_prefix, bad_prev_chars)
                    {
                        continue;
                    }
                } else if extra_prefix.is_empty() && !has_english_word_boundary(hay, full.start()) {
                    continue;
                }
                if followed_by_file_ext(&hay[full.end()..]) {
                    continue;
                }

                let s_marker = if num_expr.starts_with('S') || num_expr.starts_with('s') {
                    "S"
                } else {
                    ""
                };
                if !kind.matches_prefix_scope(extra_prefix, s_marker) {
                    continue;
                }

                let is_chinese = is_cjk_prefix_char(kw) || is_cjk_prefix_char(extra_prefix);
                let new_expr_opt = if mode == NumberingMode::Chapter {
                    rewrite_chapter_label_expr(
                        num_expr,
                        id_map,
                        p_idx,
                        full.as_str(),
                        entity_kind,
                        is_chinese,
                        &mut dangling_refs,
                    )
                } else {
                    rewrite_flat_number_expr(
                        num_expr,
                        id_map,
                        p_idx,
                        full.as_str(),
                        entity_kind,
                        is_chinese,
                        &mut dangling_refs,
                    )
                };

                if let Some(new_expr) = new_expr_opt {
                    let adjusted_word = kind.adjust_word_plurality(kw, &new_expr);
                    let replacement = format!("{extra_prefix}{adjusted_word}{space}{new_expr}");
                    push_cluster_replacement_edit(
                        &mut local_edits,
                        full.start(),
                        full.end(),
                        full.as_str(),
                        replacement,
                    );
                }
            }

            apply_cluster_renumber_edits(
                &cluster,
                &style.run_style,
                p_idx,
                &local_edits,
                opts.track_changes,
                &mut tb,
                &mut changes,
                &mut modified_paras,
                &mut patches,
            )?;
        }
    }

    let final_xml = apply_patches_or_keep(doc_xml, patches)?;
    Ok((
        final_xml,
        changes,
        dangling_refs,
        modified_paras.len(),
        native_xrefs_updated,
    ))
}

#[allow(clippy::too_many_arguments)]
fn link_caption_xrefs_core(
    doc_xml: &str,
    index: &DocumentIndex,
    blocks: &[CaptionBlockRef<'_>],
    parsed_labels: &[LabelKey],
    kind: LinkTargetKind,
    cap_re: &Regex,
    prose_single_re: &Regex,
) -> Result<(String, usize, usize, Vec<String>), ReviewError> {
    let mut next_bm_id = next_bookmark_id(index);
    let mut next_rev_id = index.revision_stats.max_id + 1;
    let seq_id = kind.seq_identifier();
    let mut label_to_bm: HashMap<(Option<String>, usize), String> = HashMap::new();
    let mut caption_para_set: HashSet<usize> = HashSet::new();
    for (b, key) in blocks.iter().zip(parsed_labels.iter()) {
        caption_para_set.insert(b.caption_para);
        if let Some(sec) = b.secondary_caption_para {
            caption_para_set.insert(sec);
        }
        let bm = b
            .bookmark_name
            .map(str::to_string)
            .unwrap_or_else(|| kind.bookmark_name(key));
        label_to_bm.insert(key.norm_key(), bm);
    }

    let compound_after_re = fig_table_compound_after_regex()
        .ok_or_else(|| ReviewError::Edit("failed to compile compound-after regex".into()))?;
    let (bad_core, bad_prev_chars) = kind.bad_prev_char_and_set();

    let mut patches = PatchSet::new();
    let mut captions_linked = 0usize;
    let mut prose_refs_linked = 0usize;
    let mut bookmarks_created = Vec::new();

    let toc_para_flags = build_toc_para_flags(index);
    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        if toc_para_flags.get(p_idx).copied().unwrap_or(false) {
            continue;
        }

        if caption_para_set.contains(&p_idx) {
            if let Some(blk) = blocks.iter().find(|b| b.caption_para == p_idx) {
                if blk.seq_field_idx.is_some() {
                    continue;
                }
                let clusters = extract_editable_clusters_with_context(
                    doc_xml,
                    para.span,
                    false,
                    index.incoming_complex_fields(para.span.start),
                )?;
                if let Some(first_cluster) = clusters.first() {
                    if first_cluster.runs.is_empty() {
                        continue;
                    }
                    let hay = &first_cluster.combined_text;
                    let trimmed_lead = hay.len() - hay.trim_start().len();
                    if let Some(caps) = cap_re.captures(&hay[trimmed_lead..])
                        && let (Some(m_full), Some(id_match)) = (caps.get(0), caps.get(4))
                    {
                        let abs_start = trimmed_lead + m_full.start();
                        let abs_end = trimmed_lead + m_full.end();
                        let raw_id = id_match.as_str();
                        let key = LabelKey::parse(raw_id)?;

                        // For chapter-numbered captions, keep chapter+sep in prefix and SEQ only the tail.
                        let (prefix_end_rel, seq_num_str) = if key.chapter.is_some() {
                            let (after_sep, tail) = split_chapter_sep_tail(raw_id);
                            (id_match.start() + after_sep, tail)
                        } else {
                            (id_match.start(), raw_id)
                        };
                        let prefix_before_num = &hay[trimmed_lead..trimmed_lead + prefix_end_rel];

                        let bm_name = label_to_bm[&key.norm_key()].clone();
                        let bm_id = next_bm_id;
                        next_bm_id += 1;
                        bookmarks_created.push(bm_name.clone());
                        captions_linked += 1;

                        let (patch_span, xml) = build_caption_seq_cluster_xml(
                            first_cluster,
                            abs_start,
                            abs_end,
                            prefix_before_num,
                            seq_id,
                            seq_num_str,
                            "",
                            bm_id,
                            &bm_name,
                            &mut next_rev_id,
                        );
                        patches.replace(patch_span, xml);
                    }
                }
            }
            continue;
        }

        let final_text = para.final_text.trim();
        if final_text.is_empty()
            || !final_text.as_bytes().iter().any(|b| b.is_ascii_digit())
            || !prose_single_re.is_match(final_text)
        {
            continue;
        }
        let clusters = extract_editable_clusters_with_context(
            doc_xml,
            para.span,
            false,
            index.incoming_complex_fields(para.span.start),
        )?;

        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_matches: Vec<(usize, usize, String, String)> = Vec::new();
            for caps in prose_single_re.captures_iter(hay) {
                let (Some(full), Some(core_m), Some(raw_m)) =
                    (caps.get(0), caps.get(2), caps.get(5))
                else {
                    continue;
                };
                let extra = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                let core = core_m.as_str();
                let s_prefix = caps.get(4).map(|m| m.as_str()).unwrap_or("");
                let raw_id = raw_m.as_str();

                if is_cjk_prefix_char(core) {
                    if core == bad_core
                        && has_bad_prev_cjk(hay, full.start(), extra, bad_prev_chars)
                    {
                        continue;
                    }
                } else if extra.is_empty() && !has_english_word_boundary(hay, full.start()) {
                    continue;
                }
                if followed_by_file_ext(&hay[full.end()..]) {
                    continue;
                }
                if !kind.matches_prefix_scope(extra, s_prefix) {
                    continue;
                }
                if compound_after_re.is_match(&hay[full.end()..]) {
                    continue;
                }
                let Ok(key) = LabelKey::parse(raw_id) else {
                    continue;
                };
                let Some(bm) = label_to_bm.get(&key.norm_key()) else {
                    continue;
                };
                local_matches.push((
                    full.start(),
                    full.end(),
                    full.as_str().to_string(),
                    bm.clone(),
                ));
            }
            if local_matches.is_empty() {
                continue;
            }

            let (patch_span, xml) =
                build_linked_prose_cluster_xml(&cluster, &local_matches, &mut next_rev_id);
            prose_refs_linked += local_matches.len();
            patches.replace(patch_span, xml);
        }
    }

    let updated = apply_patches_or_keep(doc_xml, patches)?;
    Ok((
        updated,
        captions_linked,
        prose_refs_linked,
        bookmarks_created,
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_caption_seq_cluster_xml(
    cluster: &EditableCluster,
    abs_start: usize,
    abs_end: usize,
    prefix_before_num: &str,
    seq_id: &str,
    num_str: &str,
    suffix_after_num: &str,
    bm_id: u64,
    bm_name: &str,
    next_rev_id: &mut u64,
) -> (ByteSpan, String) {
    let span = cluster_byte_span(cluster);
    let hay = &cluster.combined_text;
    let run_offsets = cluster_run_offsets(cluster);
    let lead_xml = emit_cluster_slice(cluster, &run_offsets, 0, abs_start, false);
    let tail_xml = emit_cluster_slice(cluster, &run_offsets, abs_end, hay.len(), false);

    let num_search_start = (abs_start + prefix_before_num.len()).min(abs_end);
    let num_search_end = abs_end
        .saturating_sub(suffix_after_num.len())
        .max(num_search_start);
    let num_off = hay[num_search_start..num_search_end]
        .rfind(num_str)
        .map(|p| num_search_start + p)
        .unwrap_or_else(|| {
            hay[abs_start..abs_end]
                .rfind(num_str)
                .map(|p| abs_start + p)
                .unwrap_or(abs_start)
        });
    let seq_rpr = cluster_rpr_at(cluster, &run_offsets, num_off).unwrap_or("");
    let seq_field = build_complex_field(seq_rpr, &format!(" SEQ {seq_id} \\* ARABIC "), num_str);

    let mut xml = String::new();
    let mut trailing_reopen: Option<String> = None;
    xml.push_str(&lead_xml);
    if cluster.ins_wrapper.is_some() {
        xml.push_str("</w:ins>");
    }
    xml.push_str(&format!(
        r#"<w:bookmarkStart w:id="{bm_id}" w:name="{}"/>"#,
        escape_xml_attr(bm_name)
    ));
    if !prefix_before_num.is_empty() {
        if hay[abs_start..abs_end].starts_with(prefix_before_num) {
            xml.push_str(&emit_cluster_slice(
                cluster,
                &run_offsets,
                abs_start,
                abs_start + prefix_before_num.len(),
                false,
            ));
        } else {
            xml.push_str(&build_run_with_rpr_xml(
                cluster_rpr_at(cluster, &run_offsets, abs_start),
                prefix_before_num,
                false,
            ));
        }
    }
    xml.push_str(&seq_field);
    if !suffix_after_num.is_empty() {
        let suf_start = abs_end.saturating_sub(suffix_after_num.len());
        if hay[abs_start..abs_end].ends_with(suffix_after_num) {
            xml.push_str(&emit_cluster_slice(
                cluster,
                &run_offsets,
                suf_start,
                abs_end,
                false,
            ));
        } else {
            xml.push_str(&build_run_with_rpr_xml(
                cluster_rpr_at(cluster, &run_offsets, suf_start),
                suffix_after_num,
                false,
            ));
        }
    }
    xml.push_str(&format!(r#"<w:bookmarkEnd w:id="{bm_id}"/>"#));
    if let Some(ref ins) = cluster.ins_wrapper {
        let reopen = crate::track::reopen_ins_tag_with_id(&ins.open_tag, *next_rev_id);
        *next_rev_id += 1;
        xml.push_str(&reopen);
        trailing_reopen = Some(reopen);
    }
    if !tail_xml.is_empty() {
        xml.push_str(&tail_xml);
        trailing_reopen = None;
    }
    let patch_span = crate::track::finalize_split_ins_patch(
        cluster.ins_wrapper.as_ref(),
        span.start,
        span.end,
        &mut xml,
        trailing_reopen.as_deref(),
    );
    (patch_span, xml)
}

fn build_linked_prose_cluster_xml(
    cluster: &EditableCluster,
    local_matches: &[(usize, usize, String, String)],
    next_rev_id: &mut u64,
) -> (ByteSpan, String) {
    let span = cluster_byte_span(cluster);
    let hay = &cluster.combined_text;
    let run_offsets = cluster_run_offsets(cluster);
    let mut xml = String::new();
    let mut last_reopen: Option<String> = None;
    let mut cursor = 0usize;
    for (s, e, matched, bm) in local_matches {
        if *s > cursor {
            xml.push_str(&emit_cluster_slice(
                cluster,
                &run_offsets,
                cursor,
                *s,
                false,
            ));
        }
        if cluster.ins_wrapper.is_some() {
            xml.push_str("</w:ins>");
        }
        let field_rpr = cluster_rpr_at(cluster, &run_offsets, *s).unwrap_or("");
        let display_runs_xml = if hay.get(*s..*e) == Some(matched.as_str()) {
            emit_cluster_slice(cluster, &run_offsets, *s, *e, false)
        } else {
            build_run_with_rpr_xml(Some(field_rpr), matched, false)
        };
        let ref_field = build_complex_field_with_display_xml(
            field_rpr,
            &format!(" REF {bm} \\h "),
            &display_runs_xml,
        );
        xml.push_str(&ref_field);
        if let Some(ref ins) = cluster.ins_wrapper {
            let reopen = crate::track::reopen_ins_tag_with_id(&ins.open_tag, *next_rev_id);
            *next_rev_id += 1;
            xml.push_str(&reopen);
            last_reopen = Some(reopen);
        }
        cursor = *e;
    }
    if cursor < hay.len() {
        xml.push_str(&emit_cluster_slice(
            cluster,
            &run_offsets,
            cursor,
            hay.len(),
            false,
        ));
        last_reopen = None;
    }
    let patch_span = crate::track::finalize_split_ins_patch(
        cluster.ins_wrapper.as_ref(),
        span.start,
        span.end,
        &mut xml,
        last_reopen.as_deref(),
    );
    (patch_span, xml)
}

fn build_field_display_replacement(
    doc_xml: &str,
    field: &FieldSpan,
    new_display: &str,
) -> Option<(ByteSpan, String)> {
    let sep = field.separate_run_span?;
    let end = field.end_run_span?;
    if sep.end > end.start {
        return None;
    }
    let old_slice = &doc_xml[sep.end..end.start];

    let mut reader = Reader::from_str(old_slice);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut in_run = false;
    let mut run_start = 0usize;
    let mut rpr_depth = 0usize;
    let mut rpr_start = 0usize;
    let mut rpr_change_depth = 0usize;
    let mut cur_rpr: Option<&str> = None;
    let mut cur_has_wt = false;
    let mut cur_has_non_wt = false;
    let mut cur_wt_spans: Vec<ByteSpan> = Vec::new();
    let mut wt_start: Option<usize> = None;

    let mut first_text_rpr: Option<&str> = None;
    let mut first_any_rpr: Option<&str> = None;
    let mut pure_text_runs: Vec<ByteSpan> = Vec::new();
    let mut mixed_wt_spans: Vec<ByteSpan> = Vec::new();
    let mut first_mixed_run_start: Option<usize> = None;
    let mut last_start_marker_end: Option<usize> = None;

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
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if matches!(qname, "w:del" | "w:moveFrom") {
                    del_depth += 1;
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }
                if qname == "w:txbxContent" {
                    txbx_depth += 1;
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                if !in_run {
                    if qname == "w:r" {
                        in_run = true;
                        run_start = ev_start;
                        rpr_depth = 0;
                        rpr_change_depth = 0;
                        cur_rpr = None;
                        cur_has_wt = false;
                        cur_has_non_wt = false;
                        cur_wt_spans.clear();
                        wt_start = None;
                    }
                    continue;
                }
                if rpr_depth > 0 {
                    if qname == "w:rPrChange" {
                        rpr_change_depth += 1;
                    } else if qname == "w:rPr" {
                        rpr_depth += 1;
                    }
                    continue;
                }
                match qname {
                    "w:rPrChange" => rpr_change_depth += 1,
                    "w:rPr" if rpr_change_depth == 0 => {
                        rpr_depth = 1;
                        rpr_start = ev_start;
                    }
                    "w:t" if rpr_change_depth == 0 => {
                        cur_has_wt = true;
                        wt_start = Some(ev_start);
                    }
                    "w:fldChar"
                    | "w:instrText"
                    | "w:commentReference"
                    | "w:drawing"
                    | "w:pict"
                    | "w:object"
                    | "w:footnoteReference"
                    | "w:endnoteReference"
                        if rpr_change_depth == 0 =>
                    {
                        cur_has_non_wt = true;
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || del_depth > 0 || txbx_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let qname = qn.as_ref();
                if !in_run {
                    if matches!(qname, "w:commentRangeStart" | "w:bookmarkStart") {
                        last_start_marker_end = Some(ev_end);
                    }
                    continue;
                }
                if rpr_depth == 0 && rpr_change_depth == 0 {
                    match qname {
                        "w:rPr" => {
                            if cur_rpr.is_none() {
                                cur_rpr = Some(&old_slice[ev_start..ev_end]);
                            }
                        }
                        "w:t" => {
                            cur_has_wt = true;
                            cur_wt_spans.push(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                        }
                        "w:fldChar"
                        | "w:instrText"
                        | "w:commentReference"
                        | "w:drawing"
                        | "w:pict"
                        | "w:object"
                        | "w:footnoteReference"
                        | "w:endnoteReference" => {
                            cur_has_non_wt = true;
                        }
                        _ => {}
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
                if fallback_depth > 0 {
                    continue;
                }
                if matches!(qname, "w:del" | "w:moveFrom") {
                    del_depth = del_depth.saturating_sub(1);
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }
                if qname == "w:txbxContent" {
                    txbx_depth = txbx_depth.saturating_sub(1);
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                if !in_run {
                    if matches!(qname, "w:commentRangeStart" | "w:bookmarkStart") {
                        last_start_marker_end = Some(ev_end);
                    }
                    continue;
                }
                match qname {
                    "w:rPrChange" => {
                        rpr_change_depth = rpr_change_depth.saturating_sub(1);
                    }
                    "w:rPr" if rpr_depth > 0 => {
                        rpr_depth -= 1;
                        if rpr_depth == 0 && cur_rpr.is_none() {
                            cur_rpr = Some(&old_slice[rpr_start..ev_end]);
                        }
                    }
                    "w:t" if rpr_depth == 0 && rpr_change_depth == 0 => {
                        if let Some(s) = wt_start.take() {
                            cur_wt_spans.push(ByteSpan {
                                start: s,
                                end: ev_end,
                            });
                        }
                    }
                    "w:r" => {
                        if cur_has_wt {
                            if first_text_rpr.is_none() {
                                first_text_rpr = cur_rpr;
                            }
                            if !cur_has_non_wt {
                                pure_text_runs.push(ByteSpan {
                                    start: run_start,
                                    end: ev_end,
                                });
                            } else {
                                if first_mixed_run_start.is_none() {
                                    first_mixed_run_start = Some(run_start);
                                }
                                mixed_wt_spans.extend(cur_wt_spans.iter().copied());
                            }
                        } else if first_any_rpr.is_none() && !cur_has_non_wt {
                            first_any_rpr = cur_rpr;
                        }
                        in_run = false;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let rpr = first_text_rpr.or(first_any_rpr).unwrap_or("");
    let run_xml = format!(
        "<w:r>{rpr}<w:t{}>{}</w:t></w:r>",
        space_preserve_attr(new_display),
        escape_xml_text(new_display)
    );

    let mut ops: Vec<(ByteSpan, String)> = Vec::new();
    if let Some(&first_pure) = pure_text_runs.first() {
        ops.push((first_pure, run_xml));
        for &extra in &pure_text_runs[1..] {
            ops.push((extra, String::new()));
        }
        for &wt in &mixed_wt_spans {
            ops.push((wt, String::new()));
        }
    } else if let Some(mixed_start) = first_mixed_run_start {
        ops.push((
            ByteSpan {
                start: mixed_start,
                end: mixed_start,
            },
            run_xml,
        ));
        for &wt in &mixed_wt_spans {
            ops.push((wt, String::new()));
        }
    } else {
        let pos = last_start_marker_end.unwrap_or(0);
        ops.push((
            ByteSpan {
                start: pos,
                end: pos,
            },
            run_xml,
        ));
    }

    ops.sort_by_key(|(sp, _)| (sp.start, sp.end));
    let mut rebuilt = String::with_capacity(old_slice.len() + 64);
    let mut cursor = 0usize;
    for (sp, repl) in ops {
        if sp.start < cursor || sp.end > old_slice.len() {
            return None;
        }
        rebuilt.push_str(&old_slice[cursor..sp.start]);
        rebuilt.push_str(&repl);
        cursor = sp.end;
    }
    rebuilt.push_str(&old_slice[cursor..]);

    Some((
        ByteSpan {
            start: sep.end,
            end: end.start,
        },
        rebuilt,
    ))
}

fn replace_last_number(display: &str, new_n: usize) -> String {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    if let Some(re) = RE.get_or_init(|| Regex::new(r"\d+").ok()).as_ref()
        && let Some(m) = re.find_iter(display).last()
    {
        format!("{}{new_n}{}", &display[..m.start()], &display[m.end()..])
    } else {
        new_n.to_string()
    }
}

fn field_keyword_token(instr: &str) -> Option<&str> {
    instr.split_whitespace().next()
}

fn is_toc_field_keyword(instr: &str) -> bool {
    field_keyword_token(instr).is_some_and(|kw| {
        kw.eq_ignore_ascii_case("TOC")
            || kw.eq_ignore_ascii_case("TOF")
            || kw.eq_ignore_ascii_case("LOT")
    })
}

fn is_xref_ref_field(instr: &str) -> bool {
    field_keyword_token(instr)
        .is_some_and(|kw| kw.eq_ignore_ascii_case("REF") || kw.eq_ignore_ascii_case("NOTEREF"))
}

fn is_protected_non_xref_field(instr: &str) -> bool {
    field_keyword_token(instr).is_some_and(|kw| {
        kw.eq_ignore_ascii_case("PAGE")
            || kw.eq_ignore_ascii_case("NUMPAGES")
            || kw.eq_ignore_ascii_case("SECTIONPAGES")
            || kw.eq_ignore_ascii_case("STYLEREF")
            || kw.eq_ignore_ascii_case("TOC")
            || kw.eq_ignore_ascii_case("TOF")
            || kw.eq_ignore_ascii_case("LOT")
            || kw.eq_ignore_ascii_case("PAGEREF")
            || kw.eq_ignore_ascii_case("DATE")
            || kw.eq_ignore_ascii_case("TIME")
            || kw.eq_ignore_ascii_case("AUTHOR")
            || kw.eq_ignore_ascii_case("TITLE")
            || kw.eq_ignore_ascii_case("FILENAME")
            || kw.eq_ignore_ascii_case("HYPERLINK")
            || kw.eq_ignore_ascii_case("ADDIN")
    })
}

fn mark_para_range_diff(diff: &mut [isize], p_len: usize, start: usize, end: usize) {
    if start <= end && start < p_len {
        let clamped_end = end.min(p_len - 1);
        diff[start] += 1;
        diff[clamped_end + 1] -= 1;
    }
}

fn finalize_diff_flags(diff: &[isize], p_len: usize) -> Vec<bool> {
    let mut flags = vec![false; p_len];
    let mut running = 0isize;
    for (i, flag) in flags.iter_mut().enumerate() {
        running += diff[i];
        *flag = running > 0;
    }
    flags
}

fn build_toc_para_flags(index: &DocumentIndex) -> Vec<bool> {
    let p_len = index.paragraphs.len();
    if p_len == 0 {
        return Vec::new();
    }
    let mut diff = vec![0isize; p_len + 1];
    for f in &index.fields {
        if !is_toc_field_keyword(&f.instr_text) {
            continue;
        }
        if let Some(sp) = f.para_idx {
            let ep = f.end_para_idx.unwrap_or(sp);
            mark_para_range_diff(&mut diff, p_len, sp, ep);
        }
    }
    finalize_diff_flags(&diff, p_len)
}

/// Precomputed single-pass scan context shared across figure, table, equation, and orphan
/// caption passes so per-paragraph and per-table lookups run in `O(1)` or `O(log N)` time.
struct XrefScanContext {
    sdt_contents: Vec<(ByteSpan, bool)>,
    toc_sdt_spans: Vec<ByteSpan>,
    toc_para_flags: Vec<bool>,
    multi_para_protected_flags: Vec<bool>,
    multi_para_xref_flags: Vec<bool>,
    para_field_offsets: Vec<usize>,
    para_field_indices: Vec<usize>,
    first_bookmark_by_para: Vec<Option<usize>>,
    math_table_rows: HashSet<(Option<usize>, Option<usize>)>,
    body_level_tables: Vec<(ByteSpan, usize)>,
    non_empty_body_para_spans: Vec<ByteSpan>,
    non_empty_body_para_suffix_min_end: Vec<usize>,
}

impl XrefScanContext {
    fn new(doc_xml: &str, index: &DocumentIndex, parse_sdt: bool) -> Result<Self, ReviewError> {
        let sdt_contents = if parse_sdt && doc_xml.contains("<w:sdtContent") {
            find_sdt_content_spans(doc_xml)?
        } else {
            Vec::new()
        };
        Ok(Self::from_parts(index, sdt_contents))
    }

    fn new_lossy(doc_xml: &str, index: &DocumentIndex) -> Self {
        let sdt_contents = if doc_xml.contains("<w:sdtContent") {
            find_sdt_content_spans(doc_xml).unwrap_or_default()
        } else {
            Vec::new()
        };
        Self::from_parts(index, sdt_contents)
    }

    fn from_parts(index: &DocumentIndex, sdt_contents: Vec<(ByteSpan, bool)>) -> Self {
        let p_len = index.paragraphs.len();
        let toc_sdt_spans: Vec<ByteSpan> = sdt_contents
            .iter()
            .filter_map(|&(sp, is_toc)| is_toc.then_some(sp))
            .collect();

        let mut toc_diff = vec![0isize; p_len + 1];
        let mut protected_diff = vec![0isize; p_len + 1];
        let mut xref_diff = vec![0isize; p_len + 1];
        let mut field_counts = vec![0usize; p_len];

        for f in &index.fields {
            if let Some(sp) = f.para_idx {
                if sp < p_len {
                    field_counts[sp] += 1;
                }
                let ep = f.end_para_idx.unwrap_or(sp);
                let is_multi = f.end_para_idx > f.para_idx;
                let is_toc = is_toc_field_keyword(&f.instr_text);
                if is_toc {
                    mark_para_range_diff(&mut toc_diff, p_len, sp, ep);
                }
                if (is_multi || is_toc) && is_protected_non_xref_field(&f.instr_text) {
                    mark_para_range_diff(&mut protected_diff, p_len, sp, ep);
                }
                if is_multi && is_xref_ref_field(&f.instr_text) {
                    mark_para_range_diff(&mut xref_diff, p_len, sp, ep);
                }
            }
        }

        let toc_para_flags = finalize_diff_flags(&toc_diff, p_len);
        let multi_para_protected_flags = finalize_diff_flags(&protected_diff, p_len);
        let multi_para_xref_flags = finalize_diff_flags(&xref_diff, p_len);

        let mut para_field_offsets = Vec::with_capacity(p_len + 1);
        let mut total_indexed_fields = 0usize;
        para_field_offsets.push(0);
        for &cnt in &field_counts {
            total_indexed_fields += cnt;
            para_field_offsets.push(total_indexed_fields);
        }
        let mut para_field_indices = vec![0usize; total_indexed_fields];
        let mut cursors = para_field_offsets[..p_len].to_vec();
        for (fi, f) in index.fields.iter().enumerate() {
            if let Some(sp) = f.para_idx
                && sp < p_len
            {
                let slot = cursors[sp];
                para_field_indices[slot] = fi;
                cursors[sp] = slot + 1;
            }
        }

        let mut first_bookmark_by_para = vec![None; p_len];
        for (bi, bm) in index.bookmarks.iter().enumerate() {
            if !bm.name.starts_with("_GoBack")
                && let Some(pi) = bm.para_idx
                && pi < p_len
                && first_bookmark_by_para[pi].is_none()
            {
                first_bookmark_by_para[pi] = Some(bi);
            }
        }

        let mut math_table_rows = HashSet::new();
        for para in &index.paragraphs {
            if para.has_math {
                math_table_rows.insert((para.table_idx, para.row_idx));
            }
        }

        let mut body_level_tables = Vec::new();
        let mut non_empty_body_para_spans = Vec::new();
        let mut non_empty_body_para_suffix_min_end = Vec::new();

        if !index.tables.is_empty() {
            let mut candidate_tables: Vec<(ByteSpan, usize)> = index
                .tables
                .iter()
                .filter(|t| t.nesting_depth == 0)
                .map(|t| (t.span, t.index))
                .collect();
            if !candidate_tables.is_empty() {
                candidate_tables.sort_unstable_by_key(|(sp, _)| sp.start);
                let mut para_spans: Vec<(usize, usize)> = index
                    .paragraphs
                    .iter()
                    .map(|p| (p.span.start, p.span.end))
                    .collect();
                para_spans.sort_unstable_by_key(|&(start, _)| start);
                let mut pi = 0usize;
                let mut max_p_end = 0usize;
                for (sp, tbl_idx) in candidate_tables {
                    while pi < para_spans.len() && para_spans[pi].0 < sp.start {
                        max_p_end = max_p_end.max(para_spans[pi].1);
                        pi += 1;
                    }
                    if max_p_end <= sp.end {
                        body_level_tables.push((sp, tbl_idx));
                    }
                }
            }

            if !body_level_tables.is_empty() {
                non_empty_body_para_spans = index
                    .paragraphs
                    .iter()
                    .filter(|p| !p.in_table && !p.final_text.trim().is_empty())
                    .map(|p| p.span)
                    .collect();
                non_empty_body_para_spans.sort_unstable_by_key(|sp| sp.start);
                let len = non_empty_body_para_spans.len();
                non_empty_body_para_suffix_min_end = vec![usize::MAX; len];
                let mut running_min = usize::MAX;
                for i in (0..len).rev() {
                    running_min = running_min.min(non_empty_body_para_spans[i].end);
                    non_empty_body_para_suffix_min_end[i] = running_min;
                }
            }
        }

        Self {
            sdt_contents,
            toc_sdt_spans,
            toc_para_flags,
            multi_para_protected_flags,
            multi_para_xref_flags,
            para_field_offsets,
            para_field_indices,
            first_bookmark_by_para,
            math_table_rows,
            body_level_tables,
            non_empty_body_para_spans,
            non_empty_body_para_suffix_min_end,
        }
    }

    fn sdt_contents(&self) -> &[(ByteSpan, bool)] {
        &self.sdt_contents
    }

    fn span_inside_toc_sdt(&self, span: ByteSpan) -> bool {
        self.toc_sdt_spans
            .iter()
            .any(|sp| sp.start <= span.start && span.end <= sp.end)
    }

    fn para_inside_toc_field(&self, para_idx: usize) -> bool {
        self.toc_para_flags.get(para_idx).copied().unwrap_or(false)
    }

    fn fields_starting_in_para(&self, para_idx: usize) -> &[usize] {
        if para_idx + 1 >= self.para_field_offsets.len() {
            return &[];
        }
        let start = self.para_field_offsets[para_idx];
        let end = self.para_field_offsets[para_idx + 1];
        &self.para_field_indices[start..end]
    }

    fn find_seq_field_in_para<'a, P>(
        &self,
        index: &'a DocumentIndex,
        para_idx: usize,
        id_pred: P,
    ) -> Option<&'a wordx_span::FieldSpan>
    where
        P: Fn(&str) -> bool,
    {
        self.fields_starting_in_para(para_idx)
            .iter()
            .find_map(|&fi| {
                let f = &index.fields[fi];
                (f.balanced
                    && parse_seq_identifier(&f.instr_text)
                        .as_deref()
                        .is_some_and(&id_pred))
                .then_some(f)
            })
    }

    fn first_bookmark_name<'a>(
        &self,
        index: &'a DocumentIndex,
        para_idx: usize,
    ) -> Option<&'a str> {
        self.first_bookmark_by_para
            .get(para_idx)
            .copied()
            .flatten()
            .and_then(|bi| index.bookmarks.get(bi))
            .map(|b| b.name.as_str())
    }

    fn row_has_math(&self, table_idx: Option<usize>, row_idx: Option<usize>) -> bool {
        self.math_table_rows.contains(&(table_idx, row_idx))
    }

    fn has_non_empty_body_para_between(&self, lo: usize, hi: usize) -> bool {
        if lo > hi {
            return false;
        }
        let first_idx = self
            .non_empty_body_para_spans
            .partition_point(|sp| sp.start < lo);
        first_idx < self.non_empty_body_para_spans.len()
            && self.non_empty_body_para_suffix_min_end[first_idx] <= hi
    }

    fn find_adjacent_unclaimed_table(
        &self,
        para_span: ByteSpan,
        claimed_tables: &HashSet<usize>,
    ) -> Option<usize> {
        let fwd_idx = self
            .body_level_tables
            .partition_point(|(sp, _)| sp.start < para_span.end);
        if let Some(&(tbl_span, tbl_idx)) = self.body_level_tables.get(fwd_idx)
            && !claimed_tables.contains(&tbl_idx)
            && same_sdt_container(&self.sdt_contents, para_span, tbl_span)
            && !self.has_non_empty_body_para_between(para_span.end, tbl_span.start)
        {
            return Some(tbl_idx);
        }

        let bwd_count = self
            .body_level_tables
            .partition_point(|(sp, _)| sp.end <= para_span.start);
        if bwd_count > 0 {
            let (tbl_span, tbl_idx) = self.body_level_tables[bwd_count - 1];
            if !claimed_tables.contains(&tbl_idx)
                && same_sdt_container(&self.sdt_contents, para_span, tbl_span)
                && !self.has_non_empty_body_para_between(tbl_span.end, para_span.start)
            {
                return Some(tbl_idx);
            }
        }

        None
    }

    fn para_starts_with_single_para_field<F>(
        &self,
        doc_xml: &str,
        index: &DocumentIndex,
        para_idx: usize,
        pred: F,
    ) -> bool
    where
        F: Fn(&str) -> bool,
    {
        let fields = self.fields_starting_in_para(para_idx);
        if fields.is_empty() {
            return false;
        }
        let para = &index.paragraphs[para_idx];
        let para_text = para.final_text.trim_start();
        fields.iter().any(|&fi| {
            let f = &index.fields[fi];
            if !pred(&f.instr_text) {
                return false;
            }
            let ep = f.end_para_idx.unwrap_or(para_idx);
            if para_idx > ep {
                return false;
            }
            let disp = f.display_text.trim();
            if disp.is_empty() || !para_text.starts_with(disp) {
                return false;
            }
            if f.full_span.start < para.span.start || f.full_span.start > para.span.end {
                return false;
            }
            !prefix_has_visible_content_before_field(&doc_xml[para.span.start..f.full_span.start])
        })
    }

    fn para_starts_with_protected_field(
        &self,
        doc_xml: &str,
        index: &DocumentIndex,
        para_idx: usize,
    ) -> bool {
        if self
            .multi_para_protected_flags
            .get(para_idx)
            .copied()
            .unwrap_or(false)
        {
            return true;
        }
        self.para_starts_with_single_para_field(
            doc_xml,
            index,
            para_idx,
            is_protected_non_xref_field,
        )
    }

    fn para_starts_with_protected_or_xref_field(
        &self,
        doc_xml: &str,
        index: &DocumentIndex,
        para_idx: usize,
    ) -> bool {
        if self
            .multi_para_protected_flags
            .get(para_idx)
            .copied()
            .unwrap_or(false)
            || self
                .multi_para_xref_flags
                .get(para_idx)
                .copied()
                .unwrap_or(false)
        {
            return true;
        }
        self.para_starts_with_single_para_field(doc_xml, index, para_idx, |instr| {
            is_protected_non_xref_field(instr) || is_xref_ref_field(instr)
        })
    }
}

fn prefix_has_visible_content_before_field(prefix_xml: &str) -> bool {
    let mut reader = Reader::from_str(prefix_xml);
    reader.config_mut().trim_text(false);
    let mut p_open_seen = false;
    let mut ppr_depth = 0usize;
    let mut rpr_depth = 0usize;
    let mut skip_depth = 0usize;
    let mut in_wt = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if !p_open_seen && tag == "w:p" {
                    p_open_seen = true;
                } else if skip_depth > 0 {
                    skip_depth += 1;
                } else if matches!(
                    tag,
                    "mc:Fallback" | "w:del" | "w:moveFrom" | "w:txbxContent"
                ) {
                    skip_depth = 1;
                } else if ppr_depth > 0 {
                    ppr_depth += 1;
                } else if rpr_depth > 0 {
                    rpr_depth += 1;
                } else if tag == "w:pPr" {
                    ppr_depth = 1;
                } else if tag == "w:rPr" {
                    rpr_depth = 1;
                } else if tag == "w:t" {
                    in_wt = true;
                } else if matches!(
                    tag,
                    "w:drawing" | "w:pict" | "w:object" | "m:oMath" | "m:oMathPara"
                ) {
                    return true;
                }
            }
            Ok(Event::Empty(ref e)) => {
                if skip_depth > 0 || ppr_depth > 0 || rpr_depth > 0 {
                    continue;
                }
                let qn = e.name();
                if matches!(
                    qn.as_ref(),
                    "w:tab" | "w:br" | "w:cr" | "w:drawing" | "w:pict" | "w:object"
                ) {
                    return true;
                }
            }
            Ok(Event::Text(ref t)) => {
                if in_wt
                    && skip_depth == 0
                    && ppr_depth == 0
                    && rpr_depth == 0
                    && !t.as_ref().bytes().all(|b| b.is_ascii_whitespace())
                {
                    return true;
                }
            }
            Ok(Event::GeneralRef(_)) => {
                if in_wt && skip_depth == 0 && ppr_depth == 0 && rpr_depth == 0 {
                    return true;
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if skip_depth > 0 {
                    skip_depth -= 1;
                } else if ppr_depth > 0 {
                    ppr_depth -= 1;
                } else if rpr_depth > 0 {
                    rpr_depth -= 1;
                } else if tag == "w:t" {
                    in_wt = false;
                }
            }
            _ => {}
        }
    }
    false
}

struct SeqFieldDetails {
    identifier: String,
    reset_val: Option<usize>,
    repeat_current: bool,
    hidden: bool,
}

fn parse_seq_details(instr: &str) -> Option<SeqFieldDetails> {
    if is_protected_non_xref_field(instr) {
        return None;
    }
    let tokens = tokenize_field_instruction(instr);
    let kw = tokens.first()?;
    if !kw.eq_ignore_ascii_case("SEQ") {
        return None;
    }
    let mut identifier: Option<String> = None;
    let mut reset_val: Option<usize> = None;
    let mut repeat_current = false;
    let mut has_hidden = false;
    let mut has_format = false;

    let mut i = 1usize;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if !tok.starts_with('\\') && identifier.is_none() {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                identifier = Some(trimmed.to_string());
            }
            i += 1;
            continue;
        }
        if tok.eq_ignore_ascii_case("\\r") {
            if let Some(next) = tokens.get(i + 1)
                && let Ok(n) = next.trim().parse::<usize>()
            {
                reset_val = Some(n);
                i += 2;
                continue;
            }
        } else if let Some(rest) = tok.strip_prefix("\\r").or_else(|| tok.strip_prefix("\\R")) {
            if let Ok(n) = rest.trim().parse::<usize>() {
                reset_val = Some(n);
                i += 1;
                continue;
            }
        } else if tok.eq_ignore_ascii_case("\\c") {
            repeat_current = true;
        } else if tok.eq_ignore_ascii_case("\\h") {
            has_hidden = true;
        } else if tok.eq_ignore_ascii_case("\\*") {
            has_format = true;
            if tokens.get(i + 1).is_some_and(|n| !n.starts_with('\\')) {
                i += 2;
                continue;
            }
        } else if matches!(tok.to_ascii_lowercase().as_str(), "\\s" | "\\#")
            && tokens.get(i + 1).is_some_and(|n| !n.starts_with('\\'))
        {
            i += 2;
            continue;
        }
        i += 1;
    }

    let id = identifier?;
    Some(SeqFieldDetails {
        identifier: id,
        reset_val,
        repeat_current,
        hidden: has_hidden && !has_format,
    })
}

fn parse_seq_identifier(instr: &str) -> Option<String> {
    parse_seq_details(instr).map(|d| d.identifier)
}

fn parse_ref_target(instr: &str) -> Option<(String, String)> {
    let tokens = tokenize_field_instruction(instr);
    let kw = tokens.first()?;
    let kind = if kw.eq_ignore_ascii_case("REF") {
        "REF"
    } else if kw.eq_ignore_ascii_case("PAGEREF") {
        "PAGEREF"
    } else {
        return None;
    };
    let mut i = 1usize;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok.starts_with('\\') {
            if matches!(
                tok.to_ascii_lowercase().as_str(),
                "\\*" | "\\#" | "\\@" | "\\d"
            ) && tokens.get(i + 1).is_some()
            {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        let target = tok.trim();
        if !target.is_empty() {
            return Some((kind.to_string(), target.to_string()));
        }
        i += 1;
    }
    None
}

fn has_pageref_relative_switch(instr: &str) -> bool {
    instr
        .split_whitespace()
        .skip(1)
        .any(|tok| tok.eq_ignore_ascii_case("\\p"))
}

// ---------------------------------------------------------------------------
// Section-aware numbered display equation insertion (Tabs / 3-col Table)
// ---------------------------------------------------------------------------

const OMML_NS_URI: &str = "http://schemas.openxmlformats.org/officeDocument/2006/math";

/// Layout strategy used by [`insert_numbered_equation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NumberedEqLayout {
    #[default]
    Tabs,
    Table,
}

impl NumberedEqLayout {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tabs" | "tab" => Ok(Self::Tabs),
            "table" | "tbl" => Ok(Self::Table),
            other => Err(ReviewError::Edit(format!(
                "unknown numbered equation layout '{other}' (expected tabs|table)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tabs => "tabs",
            Self::Table => "table",
        }
    }
}

/// Options controlling [`insert_numbered_equation`].
#[derive(Debug, Clone, Default)]
pub struct NumberedEqOptions {
    pub layout: NumberedEqLayout,
    pub label: Option<String>,
    pub seq: bool,
}

/// Result returned by [`insert_numbered_equation`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NumberedEqReport {
    pub action: String,
    pub layout: String,
    pub label: String,
    pub seq: bool,
    pub bookmark_name: Option<String>,
    pub printable_width_dxa: u32,
    pub para_idx: usize,
}

fn unique_eq_bookmark_name(index: &DocumentIndex, raw_num: &str, bm_id: u64) -> String {
    let suffix: String = raw_num
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let candidate = if suffix.is_empty() {
        format!("_RefEq_{bm_id}")
    } else {
        format!("_RefEq_{suffix}")
    };
    if index.bookmarks.iter().any(|b| b.name == candidate) {
        format!("{candidate}_{bm_id}")
    } else {
        candidate
    }
}

/// Inserts a section-aware numbered display equation before or after `anchor` using either
/// centered/right `<w:tabs>` stops (`layout = Tabs`) or a borderless 3-column `15%/70%/15%`
/// `<w:tbl>` (`layout = Table`), optionally emitting a bookmarked `SEQ Equation \* ARABIC` field
/// and safely ensuring `xmlns:m` on `<w:document>`.
pub fn insert_numbered_equation(
    doc_xml: &str,
    anchor: &ParaSelector,
    before: bool,
    latex: &str,
    opts: &NumberedEqOptions,
) -> Result<(String, NumberedEqReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let para = resolve_paragraph(&index, anchor)?;
    if para.in_textbox {
        return Err(ReviewError::Edit(format!(
            "cannot insert numbered equation relative to textbox paragraph p{}",
            para.index
        )));
    }

    let insert_offset = if opts.layout == NumberedEqLayout::Table && para.in_table {
        if let Some(tbl) = index.tables.iter().find(|t| {
            t.nesting_depth == 0 && t.span.start <= para.span.start && para.span.end <= t.span.end
        }) {
            if before { tbl.span.start } else { tbl.span.end }
        } else if before {
            para.span.start
        } else {
            para.span.end
        }
    } else if before {
        para.span.start
    } else {
        para.span.end
    };

    let tpl = extract_para_style_template(para.span.slice(doc_xml));
    let base_rpr = RunBuilder::from_style("", &tpl.run_style).build_rpr_xml();
    let w_dxa = section_usable_width_twips_at_offset(doc_xml, insert_offset).max(1200);
    let omml = wordx_omml::compile_latex_to_omml(latex, false)
        .map_err(|e| ReviewError::Edit(e.to_string()))?;

    let raw_num = match opts.label {
        Some(ref raw) => {
            let cleaned = raw
                .trim()
                .trim_start_matches('(')
                .trim_end_matches(')')
                .trim();
            if cleaned.is_empty() {
                return Err(ReviewError::Edit(
                    "equation --label cannot be empty".to_string(),
                ));
            }
            cleaned.to_string()
        }
        None => {
            let existing =
                detect_equation_blocks_with_opts(doc_xml, &index, &XrefOptions::default())?;
            (existing.len() + 1).to_string()
        }
    };
    let label_display = format!("({raw_num})");

    let (label_xml, bookmark_name) = if opts.seq {
        let bm_id = next_bookmark_id(&index);
        let bm_name = unique_eq_bookmark_name(&index, &raw_num, bm_id);
        let open_run = RunBuilder::from_style("(", &tpl.run_style).build_xml();
        let seq_field = build_complex_field(&base_rpr, " SEQ Equation \\* ARABIC ", &raw_num);
        let close_run = RunBuilder::from_style(")", &tpl.run_style).build_xml();
        let xml = format!(
            r#"<w:bookmarkStart w:id="{bm_id}" w:name="{}"/>{open_run}{seq_field}{close_run}<w:bookmarkEnd w:id="{bm_id}"/>"#,
            escape_xml_attr(&bm_name)
        );
        (xml, Some(bm_name))
    } else {
        let xml = RunBuilder::from_style(&label_display, &tpl.run_style).build_xml();
        (xml, None)
    };

    let eq_xml = match opts.layout {
        NumberedEqLayout::Tabs => {
            let center_pos = w_dxa / 2;
            format!(
                r#"<w:p><w:pPr><w:tabs><w:tab w:val="center" w:pos="{center_pos}"/><w:tab w:val="right" w:pos="{w_dxa}"/></w:tabs></w:pPr><w:r><w:tab/></w:r>{omml}<w:r><w:tab/></w:r>{label_xml}</w:p>"#
            )
        }
        NumberedEqLayout::Table => {
            let left_w = (w_dxa * 15) / 100;
            let right_w = (w_dxa * 15) / 100;
            let mid_w = w_dxa.saturating_sub(left_w + right_w);
            format!(
                concat!(
                    r#"<w:tbl>"#,
                    r#"<w:tblPr>"#,
                    r#"<w:tblW w:w="{w_dxa}" w:type="dxa"/>"#,
                    r#"<w:jc w:val="center"/>"#,
                    r#"<w:tblBorders>"#,
                    r#"<w:top w:val="none" w:sz="0" w:space="0" w:color="auto"/>"#,
                    r#"<w:left w:val="none" w:sz="0" w:space="0" w:color="auto"/>"#,
                    r#"<w:bottom w:val="none" w:sz="0" w:space="0" w:color="auto"/>"#,
                    r#"<w:right w:val="none" w:sz="0" w:space="0" w:color="auto"/>"#,
                    r#"<w:insideH w:val="none" w:sz="0" w:space="0" w:color="auto"/>"#,
                    r#"<w:insideV w:val="none" w:sz="0" w:space="0" w:color="auto"/>"#,
                    r#"</w:tblBorders>"#,
                    r#"<w:tblLayout w:type="fixed"/>"#,
                    r#"<w:tblLook w:val="0000"/>"#,
                    r#"</w:tblPr>"#,
                    r#"<w:tblGrid><w:gridCol w:w="{left_w}"/><w:gridCol w:w="{mid_w}"/><w:gridCol w:w="{right_w}"/></w:tblGrid>"#,
                    r#"<w:tr><w:trPr><w:cantSplit/></w:trPr>"#,
                    r#"<w:tc><w:tcPr><w:tcW w:w="{left_w}" w:type="dxa"/><w:vAlign w:val="center"/></w:tcPr><w:p/></w:tc>"#,
                    r#"<w:tc><w:tcPr><w:tcW w:w="{mid_w}" w:type="dxa"/><w:vAlign w:val="center"/></w:tcPr><w:p><w:pPr><w:jc w:val="center"/></w:pPr>{omml}</w:p></w:tc>"#,
                    r#"<w:tc><w:tcPr><w:tcW w:w="{right_w}" w:type="dxa"/><w:vAlign w:val="center"/></w:tcPr><w:p><w:pPr><w:jc w:val="right"/></w:pPr>{label_xml}</w:p></w:tc>"#,
                    r#"</w:tr></w:tbl>"#
                ),
                w_dxa = w_dxa,
                left_w = left_w,
                mid_w = mid_w,
                right_w = right_w,
                omml = omml,
                label_xml = label_xml,
            )
        }
    };

    let mut patches = PatchSet::new();
    patches.insert_at(insert_offset, eq_xml);
    let patched = patches.apply(doc_xml)?;
    let final_xml = ensure_part_xmlns(&patched, "xmlns:m", OMML_NS_URI)?;
    verify_well_formed_xml(&final_xml)?;

    let new_idx = DocumentIndex::parse(&final_xml)?;
    let inserted_para_idx = match opts.layout {
        NumberedEqLayout::Tabs => new_idx
            .paragraphs
            .iter()
            .find(|p| p.span.start >= insert_offset)
            .map(|p| p.index)
            .unwrap_or(para.index),
        NumberedEqLayout::Table => new_idx
            .paragraphs
            .iter()
            .filter(|p| p.span.start >= insert_offset)
            .nth(1)
            .map(|p| p.index)
            .unwrap_or(para.index),
    };

    Ok((
        final_xml,
        NumberedEqReport {
            action: "math_insert_numbered".to_string(),
            layout: opts.layout.as_str().to_string(),
            label: label_display,
            seq: opts.seq,
            bookmark_name,
            printable_width_dxa: w_dxa,
            para_idx: inserted_para_idx,
        },
    ))
}

// ---------------------------------------------------------------------------
// Cross-document figure/table mention renumbering
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CrossDocRenumberOptions {
    #[serde(default)]
    pub deleted_numbers: Vec<usize>,
    #[serde(default)]
    pub figure_scope: Option<FigureScope>,
    #[serde(default)]
    pub table_scope: Option<TableScope>,
    #[serde(default)]
    pub numbering: NumberingMode,
    #[serde(default)]
    pub chapter: Option<String>,
    #[serde(default)]
    pub custom_label: Option<String>,
    #[serde(default)]
    pub track_changes: bool,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub date_iso: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrossDocRenumberReport {
    pub entity_kind: String,
    pub scope: String,
    pub mapping: Vec<(usize, usize)>,
    pub replacements: usize,
    pub paragraphs_modified: usize,
    pub native_xrefs_updated: usize,
    pub changes: Vec<RenumberEdit>,
    pub dangling_refs: Vec<DanglingRef>,
}

enum CrossDocTarget {
    Figure(FigureScope),
    Table(TableScope),
}

fn resolve_cross_doc_target(
    label: &str,
    opts: &CrossDocRenumberOptions,
) -> Result<CrossDocTarget, ReviewError> {
    if let Some(s) = opts.figure_scope {
        return Ok(CrossDocTarget::Figure(s));
    }
    if let Some(s) = opts.table_scope {
        return Ok(CrossDocTarget::Table(s));
    }
    let trimmed = label.trim();
    let low = trimmed.to_ascii_lowercase();
    let is_table = low.contains("table") || low.contains("tab") || trimmed.contains('表');
    let is_figure = low.contains("fig") || trimmed.contains('图');
    let is_ext = low.contains("extended")
        || low
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w == "ed")
        || trimmed.contains("扩展数据")
        || trimmed.contains("拓展数据");
    let is_supp = low.contains("supp")
        || low
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w == "si")
        || trimmed.contains("补充")
        || trimmed.contains('附');

    if is_table {
        let scope = if is_ext {
            TableScope::ExtendedData
        } else if is_supp {
            TableScope::Supplementary
        } else {
            TableScope::Main
        };
        Ok(CrossDocTarget::Table(scope))
    } else if is_figure || low == "main" || low == "extended_data" || low == "supplementary" {
        let scope = if is_ext || low == "extended_data" {
            FigureScope::ExtendedData
        } else if is_supp || low == "supplementary" {
            FigureScope::Supplementary
        } else {
            FigureScope::Main
        };
        Ok(CrossDocTarget::Figure(scope))
    } else {
        Err(ReviewError::Edit(format!(
            "unknown cross-doc mention label '{label}' (expected figure|table|extended_data|supplementary)"
        )))
    }
}

fn max_ascii_number_in_doc(index: &DocumentIndex) -> usize {
    let mut best = 0usize;
    for p in &index.paragraphs {
        let mut cur = 0usize;
        let mut in_digits = false;
        for b in p.final_text.bytes() {
            if b.is_ascii_digit() {
                in_digits = true;
                cur = cur.saturating_mul(10).saturating_add((b - b'0') as usize);
                if cur > 10_000 {
                    cur = 10_000;
                }
            } else if in_digits {
                best = best.max(cur);
                cur = 0;
                in_digits = false;
            }
        }
        if in_digits {
            best = best.max(cur);
        }
    }
    best
}

fn parse_cross_doc_bookmark_num(bm: &str, scope_prefix: &str) -> Option<usize> {
    let rest = bm.strip_prefix(scope_prefix)?;
    let digits = rest.strip_prefix('S').unwrap_or(rest);
    digits.parse::<usize>().ok()
}

/// Applies a simultaneous, collision-free cross-document renumbering permutation `old_to_new`
/// to all matching Figure/Table prose mentions (singular, plural, ranges, En-dash/hyphen, CJK)
/// and matching native `REF` fields within `doc_xml`.
pub fn renumber_cross_doc_mentions(
    doc_xml: &str,
    label: &str,
    old_to_new: &[(usize, usize)],
    opts: &CrossDocRenumberOptions,
) -> Result<(String, CrossDocRenumberReport), ReviewError> {
    let target = resolve_cross_doc_target(label, opts)?;
    let index = DocumentIndex::parse(doc_xml)?;
    let deleted_set: HashSet<usize> = opts.deleted_numbers.iter().copied().collect();

    let (entity_kind, scope_label, scope_bm_prefix, ref_re) = match target {
        CrossDocTarget::Figure(scope) => {
            let scope_str = match scope {
                FigureScope::Main => "main",
                FigureScope::ExtendedData => "extended_data",
                FigureScope::Supplementary => "supplementary",
            };
            let bm_prefix = match scope {
                FigureScope::Main => "_RefWordxFig",
                FigureScope::ExtendedData => "_RefWordxEDFig",
                FigureScope::Supplementary => "_RefWordxSuppFig",
            };
            let re = build_figure_prose_regex(
                opts.custom_label.as_deref(),
                opts.numbering == NumberingMode::Chapter,
            )?;
            ("figure".to_string(), scope_str.to_string(), bm_prefix, re)
        }
        CrossDocTarget::Table(scope) => {
            let scope_str = match scope {
                TableScope::Main => "main",
                TableScope::ExtendedData => "extended_data",
                TableScope::Supplementary => "supplementary",
            };
            let bm_prefix = match scope {
                TableScope::Main => "_RefWordxTbl",
                TableScope::ExtendedData => "_RefWordxEDTbl",
                TableScope::Supplementary => "_RefWordxSuppTbl",
            };
            let re = build_table_prose_regex(
                opts.custom_label.as_deref(),
                opts.numbering == NumberingMode::Chapter,
            )?;
            ("table".to_string(), scope_str.to_string(), bm_prefix, re)
        }
    };

    if old_to_new.is_empty() && deleted_set.is_empty() {
        return Ok((
            doc_xml.to_string(),
            CrossDocRenumberReport {
                entity_kind,
                scope: scope_label,
                mapping: Vec::new(),
                replacements: 0,
                paragraphs_modified: 0,
                native_xrefs_updated: 0,
                changes: Vec::new(),
                dangling_refs: Vec::new(),
            },
        ));
    }

    let explicit_map: HashMap<usize, usize> = old_to_new.iter().copied().collect();
    let max_n = old_to_new
        .iter()
        .flat_map(|&(a, b)| [a, b])
        .chain(deleted_set.iter().copied())
        .chain(std::iter::once(max_ascii_number_in_doc(&index)))
        .max()
        .unwrap_or(0)
        .min(10_000);

    let ch_opt = opts
        .chapter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase);
    let mut id_map: HashMap<(Option<String>, usize), LabelKey> = HashMap::new();
    for n in 1..=max_n {
        if deleted_set.contains(&n) {
            continue;
        }
        let new_n = explicit_map.get(&n).copied().unwrap_or(n);
        let lbl = match ch_opt {
            Some(ref ch) if opts.numbering == NumberingMode::Chapter => {
                LabelKey::chaptered(ch.clone(), '-', new_n)
            }
            _ => LabelKey::flat(new_n),
        };
        id_map.insert((ch_opt.clone(), n), lbl);
    }

    let mut tb = TrackChangeBuilder::new(
        if opts.author.trim().is_empty() {
            "WordX"
        } else {
            &opts.author
        },
        opts.date_iso.as_deref().unwrap_or("2026-01-01T00:00:00Z"),
        index.revision_stats.max_id,
    );
    let mut patches = PatchSet::new();
    let mut changes = Vec::new();
    let mut dangling_refs = Vec::new();
    let mut modified_paras = BTreeSet::new();
    let mut native_xrefs_updated = 0usize;

    // 1. Update matching native REF field display text if any exist in the sibling doc
    for f in &index.fields {
        if !f.balanced {
            continue;
        }
        if let Some((kind, ref_bm)) = parse_ref_target(&f.instr_text)
            && kind == "REF"
            && let Some(old_n) = parse_cross_doc_bookmark_num(&ref_bm, scope_bm_prefix)
        {
            if deleted_set.contains(&old_n) {
                dangling_refs.push(DanglingRef {
                    para_index: f.para_idx.unwrap_or(0),
                    text: f.display_text.trim().to_string(),
                    missing_number: Some(old_n),
                    reason: format!(
                        "{entity_kind} {old_n} referenced by native REF '{ref_bm}' was deleted"
                    ),
                });
            } else if let Some(&new_n) = explicit_map.get(&old_n) {
                let new_lbl = LabelKey::flat(new_n);
                let new_disp =
                    format_label_for_display_change(&f.display_text, &new_lbl, opts.numbering);
                if new_disp != f.display_text
                    && let Some((span, xml)) =
                        build_field_display_replacement(doc_xml, f, &new_disp)
                {
                    patches.replace(span, xml);
                    native_xrefs_updated += 1;
                    if let Some(pi) = f.para_idx {
                        modified_paras.insert(pi);
                    }
                }
            }
        }
    }

    // 2. Single-pass collision-free prose rewrite against original clusters
    let toc_para_flags = build_toc_para_flags(&index);
    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        if toc_para_flags.get(p_idx).copied().unwrap_or(false) {
            continue;
        }
        let final_text = para.final_text.trim();
        if final_text.is_empty()
            || !final_text.as_bytes().iter().any(|b| b.is_ascii_digit())
            || !ref_re.is_match(final_text)
        {
            continue;
        }

        let style = extract_para_style_template(para.span.slice(doc_xml));
        let clusters = extract_editable_clusters_with_context(
            doc_xml,
            para.span,
            false,
            index.incoming_complex_fields(para.span.start),
        )?;

        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_edits: Vec<(usize, usize, String, String)> = Vec::new();

            for caps in ref_re.captures_iter(hay) {
                let (Some(full), Some(kw_m), Some(space_m), Some(num_m)) =
                    (caps.get(0), caps.get(2), caps.get(3), caps.get(4))
                else {
                    continue;
                };
                let extra_prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                let kw = kw_m.as_str();
                let space = space_m.as_str();
                let num_expr = num_m.as_str();

                let s_marker = if num_expr.starts_with('S') || num_expr.starts_with('s') {
                    "S"
                } else {
                    ""
                };

                match target {
                    CrossDocTarget::Figure(expected_scope) => {
                        if is_cjk_prefix_char(kw) {
                            if kw == "图"
                                && has_bad_prev_cjk(
                                    hay,
                                    full.start(),
                                    extra_prefix,
                                    BAD_PREV_CHARS_TU,
                                )
                            {
                                continue;
                            }
                        } else if extra_prefix.is_empty()
                            && !has_english_word_boundary(hay, full.start())
                        {
                            continue;
                        }
                        if followed_by_file_ext(&hay[full.end()..]) {
                            continue;
                        }
                        if scope_of_fig_prefix(extra_prefix, s_marker) != expected_scope {
                            continue;
                        }
                    }
                    CrossDocTarget::Table(expected_scope) => {
                        if is_cjk_prefix_char(kw) {
                            if kw == "表"
                                && has_bad_prev_cjk(
                                    hay,
                                    full.start(),
                                    extra_prefix,
                                    BAD_PREV_CHARS_BIAO,
                                )
                            {
                                continue;
                            }
                        } else if extra_prefix.is_empty()
                            && !has_english_word_boundary(hay, full.start())
                        {
                            continue;
                        }
                        if followed_by_file_ext(&hay[full.end()..]) {
                            continue;
                        }
                        if scope_of_table_prefix(extra_prefix, s_marker) != expected_scope {
                            continue;
                        }
                    }
                }

                let is_chinese = is_cjk_prefix_char(kw) || is_cjk_prefix_char(extra_prefix);
                let new_expr_opt = if opts.numbering == NumberingMode::Chapter {
                    rewrite_chapter_label_expr(
                        num_expr,
                        &id_map,
                        p_idx,
                        full.as_str(),
                        &entity_kind,
                        is_chinese,
                        &mut dangling_refs,
                    )
                } else {
                    rewrite_flat_number_expr(
                        num_expr,
                        &id_map,
                        p_idx,
                        full.as_str(),
                        &entity_kind,
                        is_chinese,
                        &mut dangling_refs,
                    )
                };

                if let Some(new_expr) = new_expr_opt {
                    let adjusted_word = match target {
                        CrossDocTarget::Figure(_) => adjust_fig_word_plurality(kw, &new_expr),
                        CrossDocTarget::Table(_) => adjust_table_word_plurality(kw, &new_expr),
                    };
                    let replacement = format!("{extra_prefix}{adjusted_word}{space}{new_expr}");
                    push_cluster_replacement_edit(
                        &mut local_edits,
                        full.start(),
                        full.end(),
                        full.as_str(),
                        replacement,
                    );
                }
            }

            apply_cluster_renumber_edits(
                &cluster,
                &style.run_style,
                p_idx,
                &local_edits,
                opts.track_changes,
                &mut tb,
                &mut changes,
                &mut modified_paras,
                &mut patches,
            )?;
        }
    }

    let had_patches = !patches.is_empty();
    let final_xml = apply_patches_or_keep(doc_xml, patches)?;
    if had_patches {
        verify_well_formed_xml(&final_xml)?;
    }

    Ok((
        final_xml,
        CrossDocRenumberReport {
            entity_kind,
            scope: scope_label,
            mapping: old_to_new.to_vec(),
            replacements: changes.len(),
            paragraphs_modified: modified_paras.len(),
            native_xrefs_updated,
            changes,
            dangling_refs,
        },
    ))
}

// ---------------------------------------------------------------------------
// Front-matter extraction, audit & synchronization
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontMatterRole {
    Title,
    AuthorBlock,
    Affiliation,
    CorrespondingAuthor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontMatterParagraph {
    pub role: FrontMatterRole,
    pub para_index: usize,
    pub text: String,
    pub span: ByteSpan,
    pub has_superscripts: bool,
    pub xml: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FrontMatterSnapshot {
    pub title: Option<FrontMatterParagraph>,
    pub author_block: Option<FrontMatterParagraph>,
    pub affiliations: Vec<FrontMatterParagraph>,
    pub corresponding_author: Option<FrontMatterParagraph>,
    pub entries: Vec<FrontMatterParagraph>,
}

fn default_front_matter_max_paras() -> usize {
    12
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrontMatterSyncOptions {
    #[serde(default = "default_front_matter_max_paras")]
    pub max_paras: usize,
    #[serde(default)]
    pub check_only: bool,
}

impl Default for FrontMatterSyncOptions {
    fn default() -> Self {
        Self {
            max_paras: default_front_matter_max_paras(),
            check_only: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrontMatterDiffItem {
    pub role: FrontMatterRole,
    pub action: String,
    pub target_para_index: Option<usize>,
    pub source_text: String,
    pub target_text_before: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FrontMatterSyncReport {
    pub max_paras: usize,
    pub check_only: bool,
    pub in_sync: bool,
    pub updated_count: usize,
    pub inserted_count: usize,
    pub removed_count: usize,
    pub diffs: Vec<FrontMatterDiffItem>,
}

fn has_superscript_run(para_xml: &str) -> bool {
    superscript_runs_signature(para_xml)
        .into_iter()
        .any(|(_, is_sup)| is_sup)
}

fn is_front_matter_boundary(text: &str, style_low: &str) -> bool {
    if (style_low.starts_with("heading") && !style_low.contains("title"))
        || style_low.starts_with("abstract")
    {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    for prefix in [
        "abstract",
        "summary",
        "introduction",
        "main text",
        "methods",
        "results",
        "discussion",
        "references",
        "acknowledg",
        "extended data fig",
        "extended data table",
        "supplementary fig",
        "supplementary table",
        "supplementary note",
        "figure 1",
        "fig. 1",
        "table 1",
        "keywords",
        "key words",
    ] {
        if lower.starts_with(prefix) {
            return true;
        }
    }
    text.starts_with("摘要")
        || text.starts_with("引言")
        || text.starts_with("关键词")
        || text.starts_with("正文")
        || text.starts_with("图1")
        || text.starts_with("表1")
}

fn is_companion_doc_banner(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "extended data"
            | "extended data figures"
            | "extended data tables"
            | "supplementary information"
            | "supporting information"
            | "补充材料"
    )
}

fn looks_like_corresponding_author(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("correspond")
        || lower.contains("e-mail")
        || lower.contains("email:")
        || text.contains("通讯作者")
    {
        return true;
    }
    let trimmed = text.trim();
    trimmed.contains('@')
        && (trimmed.starts_with('*')
            || trimmed.starts_with('†')
            || lower.contains("author")
            || lower.contains("mail"))
}

fn looks_like_affiliation(text: &str, para_xml: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let first_ch = text.chars().next();
    let leading_num = first_ch.is_some_and(|c| c.is_ascii_digit());
    let has_sup = has_superscript_run(para_xml);
    // Reject obvious multi-sentence / figure-citation prose before heuristic checks.
    if !has_sup
        && !leading_num
        && ((text.ends_with('.') && text.contains(". "))
            || lower.contains("extended data fig")
            || lower.contains("supplementary fig")
            || lower.contains("supplementary table"))
    {
        return false;
    }
    let org_hit = [
        "university",
        "institute",
        "college",
        "department",
        "school of",
        "faculty of",
        "laboratory",
        "academy",
        "center for",
        "centre for",
        "hospital",
        "ministry of",
        "key lab",
        "大学",
        "学院",
        "研究所",
        "实验室",
        "中心",
    ]
    .iter()
    .any(|kw| lower.contains(kw) || text.contains(kw));
    if org_hit {
        return true;
    }
    // An affiliation line often starts with a superscript marker (e.g. `1...`, `a...`)
    // followed by a comma-separated location/address, without being an author list.
    (leading_num && (text.contains(',') || text.len() > 20))
        || (has_sup && text.contains(',') && text.chars().any(|c| c.is_ascii_digit()))
            && (text.contains("China")
                || text.contains("USA")
                || text.contains("UK")
                || text.contains("Germany")
                || text.contains("Japan"))
}

/// Extracts leading scholarly front-matter paragraphs (title, author block with
/// superscripts, affiliation lines, and corresponding author line) from `doc_xml`.
pub fn extract_front_matter(doc_xml: &str, max_paras: usize) -> FrontMatterSnapshot {
    let limit = if max_paras == 0 { 12 } else { max_paras };
    let Ok(index) = DocumentIndex::parse(doc_xml) else {
        return FrontMatterSnapshot::default();
    };
    let mut snap = FrontMatterSnapshot::default();

    for para in index.paragraphs.iter().take(limit) {
        if para.in_table || para.in_textbox || para.has_drawings {
            break;
        }
        let text = para.final_text.trim();
        if text.is_empty() {
            continue;
        }
        let style_low = para.style.as_deref().unwrap_or("").to_ascii_lowercase();
        if is_front_matter_boundary(text, &style_low) {
            break;
        }
        if snap.title.is_none() && is_companion_doc_banner(text) {
            continue;
        }
        if snap.corresponding_author.is_some() && !looks_like_corresponding_author(text) {
            break;
        }

        let para_xml = para.span.slice(doc_xml).to_string();
        let has_sup = has_superscript_run(&para_xml);

        let role = if looks_like_corresponding_author(text) {
            FrontMatterRole::CorrespondingAuthor
        } else if snap.author_block.is_some() && looks_like_affiliation(text, &para_xml) {
            FrontMatterRole::Affiliation
        } else if snap.title.is_none()
            && !style_low.contains("author")
            && !style_low.contains("affil")
            && (!looks_like_affiliation(text, &para_xml)
                || !text.chars().next().is_some_and(|c| c.is_ascii_digit()))
        {
            FrontMatterRole::Title
        } else if snap.author_block.is_none()
            && !style_low.contains("title")
            && (has_sup
                || (snap.title.is_some()
                    && !looks_like_affiliation(text, &para_xml)
                    && (!text.ends_with('.') || text.contains(','))))
        {
            FrontMatterRole::AuthorBlock
        } else if snap.title.is_none() && !looks_like_affiliation(text, &para_xml) {
            FrontMatterRole::Title
        } else if looks_like_affiliation(text, &para_xml) {
            FrontMatterRole::Affiliation
        } else if snap.author_block.is_some() || snap.title.is_some() {
            break;
        } else {
            continue;
        };

        let item = FrontMatterParagraph {
            role,
            para_index: para.index,
            text: text.to_string(),
            span: para.span,
            has_superscripts: has_sup,
            xml: para_xml,
        };
        match role {
            FrontMatterRole::Title => snap.title = Some(item.clone()),
            FrontMatterRole::AuthorBlock => snap.author_block = Some(item.clone()),
            FrontMatterRole::Affiliation => snap.affiliations.push(item.clone()),
            FrontMatterRole::CorrespondingAuthor => snap.corresponding_author = Some(item.clone()),
        }
        snap.entries.push(item);
    }

    snap
}

fn superscript_runs_signature(para_xml: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut in_r = false;
    let mut rpr_depth = 0usize;
    let mut rpr_change_depth = 0usize;
    let mut skip_depth = 0usize;
    let mut in_wt = false;
    let mut is_sup = false;
    let mut cur_text = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if skip_depth > 0 {
                    skip_depth += 1;
                    continue;
                }
                if matches!(
                    tag,
                    "w:del" | "w:moveFrom" | "mc:Fallback" | "w:txbxContent"
                ) {
                    skip_depth = 1;
                    continue;
                }
                if rpr_change_depth > 0 {
                    rpr_change_depth += 1;
                    continue;
                }
                match tag {
                    "w:r" => {
                        in_r = true;
                        rpr_depth = 0;
                        is_sup = false;
                        cur_text.clear();
                    }
                    "w:rPrChange" if rpr_depth > 0 => rpr_change_depth = 1,
                    "w:rPr" if in_r => rpr_depth += 1,
                    "w:vertAlign" if in_r && rpr_depth > 0 => {
                        for a in e.attributes().flatten() {
                            if a.key.as_ref() == "w:val" && a.value.as_ref() == "superscript" {
                                is_sup = true;
                            }
                        }
                    }
                    "w:t" if in_r && rpr_depth == 0 => in_wt = true,
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if skip_depth > 0 || rpr_change_depth > 0 {
                    continue;
                }
                if in_r && rpr_depth > 0 && e.name().as_ref() == "w:vertAlign" {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" && a.value.as_ref() == "superscript" {
                            is_sup = true;
                        }
                    }
                }
            }
            Ok(Event::Text(ref e)) if in_wt && skip_depth == 0 => {
                cur_text.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(ref e)) if in_wt && skip_depth == 0 => {
                if let Ok(t) = wordx_span::decode_general_ref(e) {
                    cur_text.push_str(&t);
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if skip_depth > 0 {
                    skip_depth -= 1;
                    continue;
                }
                if rpr_change_depth > 0 {
                    rpr_change_depth -= 1;
                    continue;
                }
                match tag {
                    "w:rPr" if rpr_depth > 0 => rpr_depth -= 1,
                    "w:t" => in_wt = false,
                    "w:r" => {
                        if !cur_text.is_empty() {
                            if let Some((prev_text, prev_sup)) = out.last_mut()
                                && *prev_sup == is_sup
                            {
                                prev_text.push_str(&cur_text);
                                cur_text.clear();
                            } else {
                                out.push((std::mem::take(&mut cur_text), is_sup));
                            }
                        }
                        in_r = false;
                        rpr_depth = 0;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    out
}

fn front_matter_para_matches(a: &FrontMatterParagraph, b: &FrontMatterParagraph) -> bool {
    a.text == b.text && superscript_runs_signature(&a.xml) == superscript_runs_signature(&b.xml)
}

fn strip_annotation_markers_xml(fragment: &str) -> String {
    let mut reader = Reader::from_str(fragment);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut del_open_stack: Vec<(String, usize)> = Vec::new();
    let mut run_start: Option<usize> = None;
    let mut run_child_depth = 0usize;
    let mut run_has_other_content = false;
    let mut run_stripped_spans: Vec<ByteSpan> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(ev) => ev,
            Err(_) => break,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Empty(ref e) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if matches!(
                    tag,
                    "w:bookmarkStart"
                        | "w:bookmarkEnd"
                        | "w:commentRangeStart"
                        | "w:commentRangeEnd"
                        | "w:commentReference"
                        | "w:footnoteReference"
                        | "w:endnoteReference"
                        | "w:hyperlink"
                ) {
                    let sp = ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    };
                    if run_start.is_some() && del_open_stack.is_empty() {
                        run_stripped_spans.push(sp);
                    } else if del_open_stack.is_empty() {
                        patches.delete(sp);
                    }
                } else if run_start.is_some()
                    && del_open_stack.is_empty()
                    && run_child_depth == 0
                    && tag != "w:rPr"
                {
                    run_has_other_content = true;
                }
            }
            Event::Start(ref e) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if tag == "w:r" && run_start.is_none() && del_open_stack.is_empty() {
                    run_start = Some(ev_start);
                    run_child_depth = 0;
                    run_has_other_content = false;
                    run_stripped_spans.clear();
                } else if tag == "w:hyperlink" {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                } else if matches!(
                    tag,
                    "w:bookmarkStart"
                        | "w:bookmarkEnd"
                        | "w:commentRangeStart"
                        | "w:commentRangeEnd"
                        | "w:commentReference"
                        | "w:footnoteReference"
                        | "w:endnoteReference"
                ) {
                    del_open_stack.push((tag.to_string(), ev_start));
                } else if run_start.is_some() && del_open_stack.is_empty() {
                    if run_child_depth == 0 && tag != "w:rPr" {
                        run_has_other_content = true;
                    }
                    run_child_depth += 1;
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if tag == "w:hyperlink" {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                } else if let Some(pos) = del_open_stack.iter().rposition(|(t, _)| t == tag) {
                    let (_, s) = del_open_stack.remove(pos);
                    let sp = ByteSpan {
                        start: s,
                        end: ev_end,
                    };
                    if run_start.is_some() && del_open_stack.is_empty() {
                        run_stripped_spans.push(sp);
                    } else if del_open_stack.is_empty() {
                        patches.delete(sp);
                    }
                } else if let Some(rs) = run_start
                    && del_open_stack.is_empty()
                {
                    if run_child_depth == 0 && tag == "w:r" {
                        if !run_stripped_spans.is_empty() {
                            if !run_has_other_content {
                                patches.delete(ByteSpan {
                                    start: rs,
                                    end: ev_end,
                                });
                            } else {
                                for sp in run_stripped_spans.drain(..) {
                                    patches.delete(sp);
                                }
                            }
                        }
                        run_start = None;
                    } else {
                        run_child_depth = run_child_depth.saturating_sub(1);
                    }
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return fragment.to_string();
    }
    patches
        .apply(fragment)
        .unwrap_or_else(|_| fragment.to_string())
}

fn remap_front_matter_rev_ids(
    fragment: &str,
    max_rev_id: &mut u64,
    rev_id_map: &mut HashMap<String, String>,
) -> String {
    let mut reader = Reader::from_str(fragment);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let Ok(ev) = reader.read_event() else {
            break;
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let qn = e.name();
                if !is_revision_id_element(qn.as_ref()) {
                    continue;
                }
                let tag = &fragment[ev_start..ev_end];
                for attr in crate::sanitize::scan_tag_attributes(tag) {
                    if attr.name == "w:id" {
                        let raw_val = &tag[attr.val_start..attr.val_end];
                        let new_id = if let Some(existing) = rev_id_map.get(raw_val) {
                            existing.clone()
                        } else {
                            *max_rev_id += 1;
                            let assigned = max_rev_id.to_string();
                            rev_id_map.insert(raw_val.to_string(), assigned.clone());
                            assigned
                        };
                        patches.replace(
                            ByteSpan {
                                start: ev_start + attr.val_start,
                                end: ev_start + attr.val_end,
                            },
                            new_id,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        fragment.to_string()
    } else {
        patches
            .apply(fragment)
            .unwrap_or_else(|_| fragment.to_string())
    }
}

fn split_para_prefix_and_inner(doc_xml: &str, para_span: ByteSpan) -> (String, String) {
    let para_xml = para_span.slice(doc_xml);
    let trimmed = para_xml.trim_end();
    if let Some(without_close) = trimmed.strip_suffix("/>") {
        return (format!("{without_close}>"), String::new());
    }
    let close_idx = para_xml.rfind("</w:p>").unwrap_or(para_xml.len());
    let mut reader = Reader::from_str(para_xml);
    let mut ppr_depth = 0usize;
    let mut inner_start: Option<usize> = None;
    loop {
        let ev = match reader.read_event() {
            Ok(ev) => ev,
            Err(_) => break,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if e.name().as_ref() == "w:p" && inner_start.is_none() {
                    inner_start = Some(ev_end);
                } else if e.name().as_ref() == "w:pPr" {
                    ppr_depth += 1;
                } else if ppr_depth == 0 {
                    break;
                }
            }
            Event::Empty(ref e) if e.name().as_ref() == "w:pPr" && ppr_depth == 0 => {
                inner_start = Some(ev_end);
                break;
            }
            Event::End(ref e) if e.name().as_ref() == "w:pPr" => {
                ppr_depth = ppr_depth.saturating_sub(1);
                if ppr_depth == 0 {
                    inner_start = Some(ev_end);
                    break;
                }
            }
            Event::Empty(_) if ppr_depth == 0 => break,
            _ => {}
        }
    }
    let split_at = inner_start
        .filter(|&i| i <= close_idx)
        .unwrap_or_else(|| para_xml.find('>').map(|i| i + 1).unwrap_or(close_idx));
    (
        para_xml[..split_at].to_string(),
        para_xml[split_at..close_idx].to_string(),
    )
}

fn sanitize_inserted_para_xml(
    src_para_xml: &str,
    target_doc_xml: &str,
    used_para_ids: &mut HashSet<String>,
    next_id_seed: &mut u32,
) -> String {
    let no_markers = strip_annotation_markers_xml(src_para_xml);
    let cleaned = strip_direct_ppr_sect_prs(&no_markers);
    let target_has_w14 = target_doc_xml
        .find("<w:body")
        .map(|i| {
            target_doc_xml[..i].contains("xmlns:w14=")
                || target_doc_xml[..i].contains("xmlns:w14 =")
        })
        .unwrap_or(false);

    static W14_PARA_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let w14_para_re = W14_PARA_RE
        .get_or_init(|| Regex::new(r#"\s+w14:(?:paraId|textId)=["'][^"']*["']"#).ok())
        .as_ref();
    static PARA_ID_CAP_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let para_id_cap_re = PARA_ID_CAP_RE
        .get_or_init(|| Regex::new(r#"w14:paraId=(["'])([^"']*)(["'])"#).ok())
        .as_ref();

    let Some(gt_idx) = cleaned.find('>') else {
        return cleaned;
    };
    let open_tag = &cleaned[..gt_idx];
    let rest = &cleaned[gt_idx..];

    let new_open = if !target_has_w14 {
        match w14_para_re {
            Some(re) => re.replace_all(open_tag, "").into_owned(),
            None => open_tag.to_string(),
        }
    } else if let Some(caps) = para_id_cap_re.and_then(|re| re.captures(open_tag)) {
        let quote = caps.get(1).map(|m| m.as_str()).unwrap_or("\"");
        let existing = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        if used_para_ids.insert(existing.to_string()) {
            open_tag.to_string()
        } else {
            let mut candidate;
            loop {
                *next_id_seed = next_id_seed.wrapping_add(1).max(1) & 0x7FFF_FFFF;
                candidate = format!("{:08X}", *next_id_seed);
                if used_para_ids.insert(candidate.clone()) {
                    break;
                }
            }
            match para_id_cap_re {
                Some(re) => re
                    .replace(open_tag, format!(r#"w14:paraId={quote}{candidate}{quote}"#))
                    .into_owned(),
                None => open_tag.to_string(),
            }
        }
    } else {
        open_tag.to_string()
    };

    format!("{new_open}{rest}")
}

fn find_body_open_end_offset(doc_xml: &str) -> Result<usize, ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) if e.name().as_ref() == "w:body" => {
                return Ok(reader.buffer_position() as usize);
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }
    Err(ReviewError::Edit(
        "target document missing <w:body> opening element".to_string(),
    ))
}

struct FrontMatterSyncState<'a> {
    source_doc_xml: &'a str,
    target_doc_xml: &'a str,
    check_only: bool,
    used_para_ids: HashSet<String>,
    next_id_seed: u32,
    max_rev_id: u64,
    rev_id_map: HashMap<String, String>,
    patches: PatchSet,
    pending_inserts: std::collections::BTreeMap<usize, Vec<String>>,
    diffs: Vec<FrontMatterDiffItem>,
    updated_count: usize,
    inserted_count: usize,
    removed_count: usize,
}

fn sync_front_matter_slot(
    state: &mut FrontMatterSyncState<'_>,
    role: FrontMatterRole,
    src_p: Option<&FrontMatterParagraph>,
    tgt_p: Option<&FrontMatterParagraph>,
    insert_offset: usize,
) {
    let Some(sp) = src_p else {
        return;
    };
    let (_, src_inner) = split_para_prefix_and_inner(state.source_doc_xml, sp.span);
    let clean_inner = strip_annotation_markers_xml(&src_inner);

    match tgt_p {
        Some(tp) => {
            if !front_matter_para_matches(sp, tp) {
                if state.check_only {
                    state.diffs.push(FrontMatterDiffItem {
                        role,
                        action: "mismatch".to_string(),
                        target_para_index: Some(tp.para_index),
                        source_text: sp.text.clone(),
                        target_text_before: Some(tp.text.clone()),
                    });
                } else {
                    let remapped_inner = remap_front_matter_rev_ids(
                        &clean_inner,
                        &mut state.max_rev_id,
                        &mut state.rev_id_map,
                    );
                    let (tgt_prefix, _) =
                        split_para_prefix_and_inner(state.target_doc_xml, tp.span);
                    state
                        .patches
                        .replace(tp.span, format!("{tgt_prefix}{remapped_inner}</w:p>"));
                    state.updated_count += 1;
                    state.diffs.push(FrontMatterDiffItem {
                        role,
                        action: "updated".to_string(),
                        target_para_index: Some(tp.para_index),
                        source_text: sp.text.clone(),
                        target_text_before: Some(tp.text.clone()),
                    });
                }
            }
        }
        None => {
            if state.check_only {
                state.diffs.push(FrontMatterDiffItem {
                    role,
                    action: "missing".to_string(),
                    target_para_index: None,
                    source_text: sp.text.clone(),
                    target_text_before: None,
                });
            } else {
                let clean_para = sanitize_inserted_para_xml(
                    &sp.xml,
                    state.target_doc_xml,
                    &mut state.used_para_ids,
                    &mut state.next_id_seed,
                );
                let remapped_para = remap_front_matter_rev_ids(
                    &clean_para,
                    &mut state.max_rev_id,
                    &mut state.rev_id_map,
                );
                state
                    .pending_inserts
                    .entry(insert_offset)
                    .or_default()
                    .push(remapped_para);
                state.inserted_count += 1;
                state.diffs.push(FrontMatterDiffItem {
                    role,
                    action: "inserted".to_string(),
                    target_para_index: None,
                    source_text: sp.text.clone(),
                    target_text_before: None,
                });
            }
        }
    }
}

/// Checks or synchronizes leading front-matter paragraphs (title, author block w/
/// superscripts, affiliations, and corresponding author line) from `source_doc_xml`
/// into `target_doc_xml` via surgical `PatchSet` edits while keeping the target's
/// `<w:document>` root, `mc:Ignorable`, styles, and remaining body/figures intact.
pub fn sync_front_matter_paragraphs(
    source_doc_xml: &str,
    target_doc_xml: &str,
    opts: &FrontMatterSyncOptions,
) -> Result<(String, FrontMatterSyncReport), ReviewError> {
    let max_paras = if opts.max_paras == 0 {
        default_front_matter_max_paras()
    } else {
        opts.max_paras
    };
    let src = extract_front_matter(source_doc_xml, max_paras);
    let tgt = extract_front_matter(target_doc_xml, max_paras);
    let tgt_idx = DocumentIndex::parse(target_doc_xml)?;
    let body_start = find_body_open_end_offset(target_doc_xml)?;

    let used_para_ids: HashSet<String> = tgt_idx
        .paragraphs
        .iter()
        .filter_map(|p| p.para_id.clone())
        .collect();
    let mut state = FrontMatterSyncState {
        source_doc_xml,
        target_doc_xml,
        check_only: opts.check_only,
        used_para_ids,
        next_id_seed: 0x5500_0001u32,
        max_rev_id: tgt_idx.revision_stats.max_id,
        rev_id_map: HashMap::new(),
        patches: PatchSet::new(),
        pending_inserts: std::collections::BTreeMap::new(),
        diffs: Vec::new(),
        updated_count: 0,
        inserted_count: 0,
        removed_count: 0,
    };

    let title_anchor = tgt
        .entries
        .first()
        .map(|e| e.span.start)
        .unwrap_or(body_start);
    sync_front_matter_slot(
        &mut state,
        FrontMatterRole::Title,
        src.title.as_ref(),
        tgt.title.as_ref(),
        title_anchor,
    );

    let author_anchor = tgt
        .title
        .as_ref()
        .map(|p| p.span.end)
        .unwrap_or(title_anchor);
    sync_front_matter_slot(
        &mut state,
        FrontMatterRole::AuthorBlock,
        src.author_block.as_ref(),
        tgt.author_block.as_ref(),
        author_anchor,
    );

    let mut aff_anchor = tgt
        .author_block
        .as_ref()
        .map(|p| p.span.end)
        .unwrap_or(author_anchor);
    for (i, sp) in src.affiliations.iter().enumerate() {
        let tp = tgt.affiliations.get(i);
        sync_front_matter_slot(
            &mut state,
            FrontMatterRole::Affiliation,
            Some(sp),
            tp,
            aff_anchor,
        );
        if let Some(existing) = tp {
            aff_anchor = existing.span.end;
        }
    }
    for extra_tp in tgt.affiliations.iter().skip(src.affiliations.len()) {
        if state.check_only {
            state.diffs.push(FrontMatterDiffItem {
                role: FrontMatterRole::Affiliation,
                action: "extra".to_string(),
                target_para_index: Some(extra_tp.para_index),
                source_text: String::new(),
                target_text_before: Some(extra_tp.text.clone()),
            });
        } else {
            let sect_prs = extract_direct_ppr_sect_prs(extra_tp.span.slice(target_doc_xml));
            if sect_prs.is_empty() {
                state.patches.delete(extra_tp.span);
            } else {
                let kept_breaks: String = sect_prs
                    .into_iter()
                    .map(|s| format!("<w:p><w:pPr>{s}</w:pPr></w:p>"))
                    .collect();
                state.patches.replace(extra_tp.span, kept_breaks);
            }
            state.removed_count += 1;
            state.diffs.push(FrontMatterDiffItem {
                role: FrontMatterRole::Affiliation,
                action: "removed".to_string(),
                target_para_index: Some(extra_tp.para_index),
                source_text: String::new(),
                target_text_before: Some(extra_tp.text.clone()),
            });
        }
    }

    let corr_anchor = tgt
        .affiliations
        .last()
        .map(|p| p.span.end)
        .unwrap_or(aff_anchor);
    sync_front_matter_slot(
        &mut state,
        FrontMatterRole::CorrespondingAuthor,
        src.corresponding_author.as_ref(),
        tgt.corresponding_author.as_ref(),
        corr_anchor,
    );

    for (offset, xmls) in state.pending_inserts {
        state.patches.insert_at(offset, xmls.join(""));
    }

    let in_sync = state.diffs.is_empty();
    let final_xml = if opts.check_only || state.patches.is_empty() {
        target_doc_xml.to_string()
    } else {
        let applied = state.patches.apply(target_doc_xml)?;
        let synced_ns = sync_root_xmlns(&applied, source_doc_xml)?;
        verify_well_formed_xml(&synced_ns)?;
        synced_ns
    };

    Ok((
        final_xml,
        FrontMatterSyncReport {
            max_paras,
            check_only: opts.check_only,
            in_sync,
            updated_count: state.updated_count,
            inserted_count: state.inserted_count,
            removed_count: state.removed_count,
            diffs: state.diffs,
        },
    ))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RichMode;

    fn default_opts(track: bool) -> EditOptions {
        EditOptions {
            track_changes: track,
            author: "Tester".into(),
            date_iso: Some("2026-11-30T00:00:00Z".into()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        }
    }

    fn ten_figure_doc() -> String {
        let mut body = String::new();
        body.push_str(
            r#"<w:p><w:r><w:t>Results show trends in Fig. 7a, Figs. 2–5, and Figs. 3, 4, and 7, while Extended Data Fig. 2 stays separate.</w:t></w:r></w:p>"#,
        );
        for n in 1..=10 {
            body.push_str(&format!(
                r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. {n} | Panel {n} description.</w:t></w:r></w:p>"#
            ));
        }
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}<w:sectPr/></w:body></w:document>"#
        )
    }

    #[test]
    fn reorders_and_deletes_ten_figures_with_compound_ranges_and_dangling_detection() {
        let doc = ten_figure_doc();
        let (out, rep) = reorder_figures(
            &doc,
            FigureScope::Main,
            Some(&[1, 7, 2, 3, 5, 6, 8, 9, 10]),
            &[4],
            &default_opts(true),
        )
        .unwrap();

        verify_well_formed_xml(&out).unwrap();
        assert_eq!(rep.deleted, vec![4]);
        assert_eq!(rep.sync.figures_detected, 9);
        let idx_out = DocumentIndex::parse(&out).unwrap();
        let p0 = &idx_out.paragraphs[0].final_text;
        assert!(p0.contains("Fig. 2a"), "got: {p0}");
        assert!(p0.contains("Figs. 3–5"), "got: {p0}");
        assert!(p0.contains("Figs. 2 and 4"), "got: {p0}");
        assert!(p0.contains("Extended Data Fig. 2"), "got: {p0}");
        assert!(
            rep.sync
                .dangling_refs
                .iter()
                .any(|d| d.missing_number == Some(4))
        );
        let caps: Vec<&str> = idx_out
            .paragraphs
            .iter()
            .filter(|p| p.final_text.contains("description."))
            .map(|p| p.final_text.as_str())
            .collect();
        assert_eq!(caps.len(), 9);
        assert!(caps[1].starts_with("Fig. 2 | Panel 7 description."));
    }

    #[test]
    fn links_seq_ref_xrefs_and_syncs_after_deletion() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Compare Fig. 1 and Fig. 2 here.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. 1 | First.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. 2 | Second.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );

        let (linked, link_rep) = link_figure_xrefs(doc, FigureScope::Main).unwrap();
        assert_eq!(link_rep.captions_linked, 2);
        assert_eq!(link_rep.prose_refs_linked, 2);
        verify_well_formed_xml(&linked).unwrap();

        let idx = DocumentIndex::parse(&linked).unwrap();
        let xrefs = list_xrefs(&idx);
        assert_eq!(xrefs.iter().filter(|x| x.kind == "SEQ").count(), 2);
        assert_eq!(xrefs.iter().filter(|x| x.kind == "REF").count(), 2);
        assert!(xrefs.iter().all(|x| !x.broken));

        let (reordered, rrep) =
            reorder_figures(&linked, FigureScope::Main, None, &[1], &default_opts(false)).unwrap();
        verify_well_formed_xml(&reordered).unwrap();
        let idx2 = DocumentIndex::parse(&reordered).unwrap();
        let p0 = &idx2.paragraphs[0].final_text;
        assert!(p0.contains("Fig. 1"), "got p0={p0}");
        assert!(
            rrep.sync
                .dangling_refs
                .iter()
                .any(|d| d.reason.contains("_RefWordxFig1"))
        );
    }

    #[test]
    fn link_figure_xrefs_splits_subpanels_and_skips_compound_ranges() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>See Fig. 1a and Fig. 2a–c, plus Figs. 2–5, Figs. 2, 4, and 7, and Figs. 1a and 2b.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. 1 | First.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. 2 | Second.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. 7 | Seventh.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );

        let (linked, rep) = link_figure_xrefs(doc, FigureScope::Main).unwrap();
        verify_well_formed_xml(&linked).unwrap();
        assert_eq!(rep.captions_linked, 3);
        assert_eq!(rep.prose_refs_linked, 2);

        let idx = DocumentIndex::parse(&linked).unwrap();
        let ref_fields: Vec<&FieldSpan> = idx
            .fields
            .iter()
            .filter(|f| f.instr_text.contains("REF "))
            .collect();
        assert_eq!(ref_fields.len(), 2);
        assert_eq!(ref_fields[0].display_text, "Fig. 1");
        assert_eq!(ref_fields[1].display_text, "Fig. 2");
        assert_eq!(
            idx.paragraphs[0].final_text,
            "See Fig. 1a and Fig. 2a–c, plus Figs. 2–5, Figs. 2, 4, and 7, and Figs. 1a and 2b."
        );
        assert!(
            linked.contains(r#"<w:fldChar w:fldCharType="end"/></w:r><w:r>"#)
                && linked.contains(r#"<w:t xml:space="preserve">a and </w:t></w:r>"#)
                && linked.contains(r#"<w:t>a–c, plus Figs. 2–5"#)
        );

        let (reordered, rrep) =
            reorder_figures(&linked, FigureScope::Main, None, &[1], &default_opts(false)).unwrap();
        verify_well_formed_xml(&reordered).unwrap();
        let idx2 = DocumentIndex::parse(&reordered).unwrap();
        let ref_after: Vec<&FieldSpan> = idx2
            .fields
            .iter()
            .filter(|f| f.instr_text.contains("REF _RefWordxFig2"))
            .collect();
        assert_eq!(ref_after.len(), 1);
        assert_eq!(ref_after[0].display_text, "Fig. 1");
        assert!(idx2.paragraphs[0].final_text.contains("Fig. 1a–c"));
        assert!(
            rrep.sync
                .dangling_refs
                .iter()
                .any(|d| d.reason.contains("_RefWordxFig1"))
        );
    }

    #[test]
    fn reorders_syncs_and_links_tables_across_scopes() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Compare Table 3, Tables 1–3, Tables 1, 2, and 3, Extended Data Table 1, and Table S2.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table 1 | First main.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Table 2 | Second main.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Table 3 | Third main.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Extended Data Table 1 | ED table.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>ED</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Table S1 | First supp.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>S1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Table S2 | Second supp.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>S2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"</w:body></w:document>"#
        );

        let (out, rep) = reorder_tables(
            doc,
            TableScope::Main,
            Some(&[3, 1]),
            &[2],
            &default_opts(true),
        )
        .unwrap();
        verify_well_formed_xml(&out).unwrap();
        assert_eq!(rep.deleted, vec![2]);
        assert_eq!(rep.sync.tables_detected, 2);
        let idx = DocumentIndex::parse(&out).unwrap();
        let p0 = &idx.paragraphs[0].final_text;
        assert!(p0.contains("Compare Table 1"), "got: {p0}");
        assert!(p0.contains("Tables 1–2"), "got: {p0}");
        assert!(p0.contains("Extended Data Table 1"), "got: {p0}");
        assert!(p0.contains("Table S2"), "got: {p0}");
        assert!(
            rep.sync
                .dangling_refs
                .iter()
                .any(|d| d.missing_number == Some(2))
        );

        let supp_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>See Table S1a, Table S2, and Tables S1–S3.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table S1 | First supp.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Table S2 | Second supp.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Table S3 | Third supp.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>3</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"</w:body></w:document>"#
        );
        let (linked_s, link_rep) = link_table_xrefs(supp_doc, TableScope::Supplementary).unwrap();
        verify_well_formed_xml(&linked_s).unwrap();
        assert_eq!(link_rep.captions_linked, 3);
        assert_eq!(link_rep.prose_refs_linked, 2);

        let (reordered_s, rrep_s) = reorder_tables(
            &linked_s,
            TableScope::Supplementary,
            None,
            &[1],
            &default_opts(false),
        )
        .unwrap();
        verify_well_formed_xml(&reordered_s).unwrap();
        let idx_s = DocumentIndex::parse(&reordered_s).unwrap();
        let p0_s = &idx_s.paragraphs[0].final_text;
        assert!(p0_s.contains("Table S1,"), "got: {p0_s}");
        assert!(p0_s.contains("Tables S1–S2"), "got: {p0_s}");
        assert!(
            rrep_s
                .sync
                .dangling_refs
                .iter()
                .any(|d| d.reason.contains("_RefWordxSuppTbl1"))
        );
    }

    #[test]
    fn syncs_and_links_eqarr_and_caption_equations_with_dangling_detection() {
        let eq1 = r#"<m:oMathPara><m:oMath><m:eqArr><m:eqArrPr><m:maxDist m:val="1"/></m:eqArrPr><m:e><m:r><m:t>E=mc</m:t></m:r><m:r><m:t>#</m:t></m:r><m:d><m:dPr/><m:e><m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>1</m:t></m:r></m:e></m:d></m:e></m:eqArr></m:oMath></m:oMathPara>"#;
        let eq3 = r#"<m:oMathPara><m:oMath><m:eqArr><m:eqArrPr><m:maxDist m:val="1"/></m:eqArrPr><m:e><m:r><m:t>F=ma</m:t></m:r><m:r><m:t>#</m:t></m:r><m:d><m:dPr/><m:e><m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>3</m:t></m:r></m:e></m:d></m:e></m:eqArr></m:oMath></m:oMathPara>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r><w:t>From Eq. (1), Eq. (2), Eqs. (1)–(3), Eq. (3a), and Equation 4, the balance holds.</w:t></w:r></w:p>"#,
                r#"<w:p>{eq1}</w:p>"#,
                r#"<w:p>{eq3}</w:p>"#,
                r#"<w:p><w:r><w:t>Equation 4 | Conservation of momentum.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#
            ),
            eq1 = eq1,
            eq3 = eq3,
        );

        let (synced, rep) = sync_equations_auto(&doc, &default_opts(true)).unwrap();
        verify_well_formed_xml(&synced).unwrap();
        assert_eq!(rep.equations_detected, 3);
        assert_eq!(rep.eq_arr_updated, 1);
        assert_eq!(rep.number_mapping, vec![(1, 1), (3, 2), (4, 3)]);
        let idx = DocumentIndex::parse(&synced).unwrap();
        assert!(idx.math_spans.iter().all(|m| !m.wrapped_in_revision));
        let blocks_after = detect_equation_blocks(&synced, &idx).unwrap();
        assert_eq!(
            blocks_after.iter().map(|b| b.number).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );

        let p0 = &idx.paragraphs[0].final_text;
        assert!(p0.contains("Eqs. (1)–(2)"), "got: {p0}");
        assert!(p0.contains("Eq. (2a)"), "got: {p0}");
        assert!(p0.contains("Equation 3"), "got: {p0}");
        assert!(idx.paragraphs[3].final_text.starts_with("Equation 3 | "));
        assert!(
            rep.dangling_refs
                .iter()
                .any(|d| d.missing_number == Some(2))
        );

        let clean_doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r><w:t>See Eq. (1), Eq. (2), Equation 3a, and Eqs. (1)–(3).</w:t></w:r></w:p>"#,
                r#"<w:p>{eq1}</w:p>"#,
                r#"<w:p>{eq2}</w:p>"#,
                r#"<w:p><w:r><w:t>Equation 3 | Energy conservation.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#
            ),
            eq1 = eq1,
            eq2 = eq3.replace("<m:t>3</m:t>", "<m:t>2</m:t>"),
        );

        let (linked, lrep) = link_equation_xrefs(&clean_doc).unwrap();
        verify_well_formed_xml(&linked).unwrap();
        assert_eq!(lrep.equations_linked, 3);
        assert_eq!(lrep.prose_refs_linked, 3);
        let idx_l = DocumentIndex::parse(&linked).unwrap();
        assert!(idx_l.math_spans.iter().all(|m| !m.wrapped_in_revision));
        let xrefs = list_xrefs(&idx_l);
        assert_eq!(xrefs.iter().filter(|x| x.kind == "SEQ").count(), 1);
        assert_eq!(xrefs.iter().filter(|x| x.kind == "REF").count(), 3);
        assert!(xrefs.iter().all(|x| !x.broken));

        let p1_span = idx_l.paragraphs[1].span;
        let mut del_patch = PatchSet::new();
        del_patch.delete(p1_span);
        let after_del = del_patch.apply(&linked).unwrap();
        let (synced2, rep2) = sync_equations_auto(&after_del, &default_opts(false)).unwrap();
        verify_well_formed_xml(&synced2).unwrap();
        let idx_s2 = DocumentIndex::parse(&synced2).unwrap();
        assert!(
            idx_s2.paragraphs[0]
                .final_text
                .contains("Eq. (1), Eq. (1), Equation 2a"),
            "got: {}",
            idx_s2.paragraphs[0].final_text
        );
        assert!(
            rep2.dangling_refs
                .iter()
                .any(|d| d.reason.contains("_RefWordxEq1"))
        );
    }

    #[test]
    fn compact_lowercase_english_and_supplementary_s_prefix_with_file_ext_guard() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>See fig1, Fig.2, fig3a, and Fig. S2, while fig2.png and config1 stay untouched.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Fig.1 First main.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Fig3 | Moved third to second.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Fig. S1 | Supp one.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Fig. S2 | Supp two.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );

        let (out, rep) = sync_figures_auto(doc, FigureScope::Main, &default_opts(false)).unwrap();
        verify_well_formed_xml(&out).unwrap();
        assert_eq!(rep.figures_detected, 2);
        let idx = DocumentIndex::parse(&out).unwrap();
        let p0 = &idx.paragraphs[0].final_text;
        assert!(p0.contains("fig1, Fig.2, fig2a, and Fig. S2"), "got: {p0}");
        assert!(
            p0.contains("fig2.png and config1 stay untouched"),
            "got: {p0}"
        );
        assert!(
            idx.paragraphs
                .iter()
                .any(|p| p.final_text.starts_with("Fig2 | Moved"))
        );

        let (supp_out, supp_rep) = reorder_figures_by_label(
            doc,
            FigureScope::Supplementary,
            None,
            &["S1".into()],
            &default_opts(false),
            &XrefOptions::default(),
        )
        .unwrap();
        verify_well_formed_xml(&supp_out).unwrap();
        assert_eq!(supp_rep.sync.figures_detected, 1);
        let sidx = DocumentIndex::parse(&supp_out).unwrap();
        assert!(
            sidx.paragraphs[0].final_text.contains("and Fig. S1,"),
            "got: {}",
            sidx.paragraphs[0].final_text
        );
    }

    #[test]
    fn chinese_chapter_numbered_and_bilingual_figures_with_false_positive_guard() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>如图1-1、图1-2(a)、图1-1至图1-3以及图2-2和Fig. 1-3所示，试图1次和地图1不应修改。</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图1-2展示了关键变化，注意正文中独立引用。</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图1-1：第一章首图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图1-2：被删图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图1-3：第一章第三图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Fig. 1-3 | Bilingual third figure in chapter 1.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图2-1：第二章首图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图2-2：第二章次图</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );

        let idx0 = DocumentIndex::parse(doc).unwrap();
        let blocks0 = detect_figure_blocks(doc, &idx0, FigureScope::Main).unwrap();
        assert_eq!(
            blocks0.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(),
            vec!["1-1", "1-2", "1-3", "2-1", "2-2"]
        );
        // Bilingual pairing claimed Fig. 1-3 under 图1-3
        assert!(blocks0[2].secondary_caption_para.is_some());

        // Delete 图1-2 -> Chapter 1 becomes 1-1, 1-2; Chapter 2 stays 2-1, 2-2!
        let (out, rep) = reorder_figures_by_label(
            doc,
            FigureScope::Main,
            None,
            &["1-2".into()],
            &default_opts(true),
            &XrefOptions::default(),
        )
        .unwrap();
        verify_well_formed_xml(&out).unwrap();
        assert_eq!(rep.sync.numbering_mode, "chapter");
        assert_eq!(rep.deleted_labels, vec!["1-2".to_string()]);
        assert_eq!(
            rep.sync.label_mapping,
            vec![
                ("1-1".into(), "1-1".into()),
                ("1-3".into(), "1-2".into()),
                ("2-1".into(), "2-1".into()),
                ("2-2".into(), "2-2".into()),
            ]
        );
        let idx = DocumentIndex::parse(&out).unwrap();
        let p0 = &idx.paragraphs[0].final_text;
        assert!(p0.contains("图1-1至图1-2"), "got: {p0}");
        assert!(p0.contains("图2-2"), "got: {p0}");
        assert!(p0.contains("Fig. 1-2"), "got: {p0}");
        assert!(p0.contains("试图1次和地图1不应修改"), "got: {p0}");
        assert!(
            rep.sync
                .dangling_refs
                .iter()
                .any(|d| d.reason.contains("1-2"))
        );

        // Verify paired bilingual English caption was also updated to Fig. 1-2
        assert!(
            idx.paragraphs
                .iter()
                .any(|p| p.final_text.starts_with("Fig. 1-2 | Bilingual"))
        );
    }

    #[test]
    fn chinese_tables_equations_and_custom_scheme_labels() {
        let eq1 = r#"<m:oMathPara><m:oMath><m:eqArr><m:eqArrPr><m:maxDist m:val="1"/></m:eqArrPr><m:e><m:r><m:t>y=ax</m:t></m:r><m:r><m:t>#</m:t></m:r><m:d><m:dPr/><m:e><m:r><m:t>1-2</m:t></m:r></m:e></m:d></m:e></m:eqArr></m:oMath></m:oMathPara>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r><w:t>如表1-3、表2-1、式(1-2)、公式（2-2）与Scheme 2所示，方式1和手表2不受影响。</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>表1-3 参数设置</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:p><w:r><w:t>表2-1 验证指标</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:p>{eq1}</w:p>"#,
                r#"<w:p><w:r><w:t>公式（2-2）：守恒方程</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Scheme 2 | Reaction pathway.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#
            ),
            eq1 = eq1,
        );

        // Chapter-numbered tables: 表1-3 -> 表1-1, 表2-1 -> 表2-1
        let (t_out, t_rep) =
            sync_tables_auto(&doc, TableScope::Main, &default_opts(false)).unwrap();
        verify_well_formed_xml(&t_out).unwrap();
        assert_eq!(t_rep.numbering_mode, "chapter");
        assert_eq!(
            t_rep.label_mapping,
            vec![("1-3".into(), "1-1".into()), ("2-1".into(), "2-1".into())]
        );
        let t_idx = DocumentIndex::parse(&t_out).unwrap();
        assert!(t_idx.paragraphs[0].final_text.contains("如表1-1、表2-1"));
        assert!(t_idx.paragraphs[0].final_text.contains("手表2不受影响"));

        // Chapter-numbered equations: #(1-2) -> #(1-1), 公式（2-2） -> 公式（2-1）
        let (e_out, e_rep) = sync_equations_auto(&t_out, &default_opts(false)).unwrap();
        verify_well_formed_xml(&e_out).unwrap();
        assert_eq!(e_rep.numbering_mode, "chapter");
        assert_eq!(e_rep.eq_arr_updated, 1);
        assert_eq!(
            e_rep.label_mapping,
            vec![("1-2".into(), "1-1".into()), ("2-2".into(), "2-1".into())]
        );
        let e_idx = DocumentIndex::parse(&e_out).unwrap();
        assert!(
            e_idx.paragraphs[0]
                .final_text
                .contains("式(1-1)、公式（2-1）")
        );
        assert!(e_idx.paragraphs[0].final_text.contains("方式1"));

        // Custom journal label `--label Scheme`
        let custom_opts = XrefOptions {
            numbering: NumberingMode::Auto,
            chapter: None,
            custom_label: Some("Scheme".into()),
        };
        let (s_out, s_rep) = sync_figures_auto_with_opts(
            &e_out,
            FigureScope::Main,
            &default_opts(false),
            &custom_opts,
        )
        .unwrap();
        verify_well_formed_xml(&s_out).unwrap();
        assert_eq!(s_rep.figures_detected, 1);
        let s_idx = DocumentIndex::parse(&s_out).unwrap();
        assert!(s_idx.paragraphs[0].final_text.contains("与Scheme 1所示"));
    }

    #[test]
    fn protects_page_numpages_sectionpages_styleref_and_toc_tof_lot_fields() {
        let toc_block = concat!(
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1. Introduction ... 1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \c "Figure" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Fig. 2 | TOF entry ... 4</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> LOT \c "Table" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Table 3 | LOT entry ... 6</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOF \c "Figure" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Fig. 3 | Multi-para TOF</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Fig. 4 | Multi-para TOF second line</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        );
        let page_fields = concat!(
            r#"<w:p><w:r><w:t xml:space="preserve">Page </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGE </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>7</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> of </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> NUMPAGES </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>12</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> (sec </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SECTIONPAGES </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>5</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t>) </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> STYLEREF "Heading 1" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Fig. 9 | Running Header</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p>"#,
        );
        let eq2 = r#"<m:oMathPara><m:oMath><m:eqArr><m:eqArrPr><m:maxDist m:val="1"/></m:eqArrPr><m:e><m:r><m:t>x=1</m:t></m:r><m:r><m:t>#</m:t></m:r><m:d><m:dPr/><m:e><m:r><m:t>2</m:t></m:r></m:e></m:d></m:e></m:eqArr></m:oMath></m:oMathPara>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"{toc_block}"#,
                r#"{page_fields}"#,
                r#"<w:p><w:r><w:t>Body cites Fig. 2, Table 2, and Eq. (2).</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. 2 | Real figure.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Table 2 | Real table.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:p>{eq2}</w:p>"#,
                r#"</w:body></w:document>"#
            ),
            toc_block = toc_block,
            page_fields = page_fields,
            eq2 = eq2,
        );

        let (native_out, native_rep) = sync_native_xrefs(&doc).unwrap();
        assert_eq!(native_rep.seq_updated, 0);
        assert_eq!(native_rep.ref_updated, 0);
        assert!(native_rep.broken_refs.is_empty());
        assert_eq!(native_out, doc);

        let (f_out, f_rep) = sync_figures_auto_with_opts(
            &doc,
            FigureScope::Main,
            &default_opts(false),
            &XrefOptions::default(),
        )
        .unwrap();
        assert_eq!(f_rep.figures_detected, 1);
        assert!(f_out.contains("Fig. 2 | TOF entry ... 4"));
        assert!(f_out.contains("Fig. 4 | Multi-para TOF second line"));
        assert!(f_out.contains("Fig. 9 | Running Header"));
        assert!(f_out.contains("<w:t>7</w:t>"));
        assert!(f_out.contains("<w:t>12</w:t>"));
        assert!(f_out.contains("<w:t>5</w:t>"));

        let (t_out, t_rep) = sync_tables_auto_with_opts(
            &f_out,
            TableScope::Main,
            &default_opts(false),
            &XrefOptions::default(),
        )
        .unwrap();
        assert_eq!(t_rep.tables_detected, 1);
        assert!(t_out.contains("Table 3 | LOT entry ... 6"));

        let (e_out, e_rep) =
            sync_equations_auto_with_opts(&t_out, &default_opts(false), &XrefOptions::default())
                .unwrap();
        assert_eq!(e_rep.equations_detected, 1);

        let (lf, lf_rep) =
            link_figure_xrefs_with_opts(&e_out, FigureScope::Main, &XrefOptions::default())
                .unwrap();
        assert_eq!(lf_rep.captions_linked, 1);
        assert_eq!(lf_rep.prose_refs_linked, 1);
        let (lt, lt_rep) =
            link_table_xrefs_with_opts(&lf, TableScope::Main, &XrefOptions::default()).unwrap();
        assert_eq!(lt_rep.captions_linked, 1);
        assert_eq!(lt_rep.prose_refs_linked, 1);
        let (le, le_rep) = link_equation_xrefs_with_opts(&lt, &XrefOptions::default()).unwrap();
        assert_eq!(le_rep.equations_linked, 1);
        assert_eq!(le_rep.prose_refs_linked, 1);
        verify_well_formed_xml(&le).unwrap();
        assert!(le.contains(r#" TOC \o "1-3" "#));
        assert!(le.contains(r#" STYLEREF "Heading 1" "#));
        assert!(le.contains(r#" PAGE "#));
        assert!(le.contains(r#" NUMPAGES "#));
        assert!(le.contains(r#" SECTIONPAGES "#));

        // Header and footer parts with PAGE / NUMPAGES / SECTIONPAGES / STYLEREF also stay untouched
        let hdr = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{page_fields}</w:hdr>"#
        );
        let ftr = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{page_fields}</w:ftr>"#
        );
        assert_eq!(sync_native_xrefs(&hdr).unwrap().0, hdr);
        assert_eq!(sync_native_xrefs(&ftr).unwrap().0, ftr);
        assert_eq!(
            sync_figures_auto_with_opts(
                &hdr,
                FigureScope::Main,
                &default_opts(false),
                &XrefOptions::default()
            )
            .unwrap()
            .0,
            hdr
        );
        assert_eq!(
            sync_tables_auto_with_opts(
                &ftr,
                TableScope::Main,
                &default_opts(false),
                &XrefOptions::default()
            )
            .unwrap()
            .0,
            ftr
        );
    }

    #[test]
    fn prefilter_and_cached_regexes_preserve_parity_across_split_runs_and_custom_labels() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>Filler paragraph without digits or labels.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Filler with 2024 digits only.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Fig. 2 | Second caption first.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table 3 | Out-of-order table.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Eq. (5) | Out-of-order eq.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Compare Fig. </w:t></w:r><w:r><w:t>2</w:t></w:r><w:r><w:t xml:space="preserve">, Table </w:t></w:r><w:r><w:t>3</w:t></w:r><w:r><w:t xml:space="preserve">, and Eq. (</w:t></w:r><w:r><w:t>5)</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Scheme 9 | Custom label caption.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>See Scheme 9 for synthesis.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let opts = default_opts(false);
        let xref_opts = XrefOptions::default();

        let (doc, f_rep) =
            sync_figures_auto_with_opts(doc, FigureScope::Main, &opts, &xref_opts).unwrap();
        assert_eq!(f_rep.figures_detected, 1);

        let (doc, t_rep) =
            sync_tables_auto_with_opts(&doc, TableScope::Main, &opts, &xref_opts).unwrap();
        assert_eq!(t_rep.tables_detected, 1);

        let (doc, e_rep) = sync_equations_auto_with_opts(&doc, &opts, &xref_opts).unwrap();
        assert_eq!(e_rep.equations_detected, 1);
        verify_well_formed_xml(&doc).unwrap();
        let synced_idx = DocumentIndex::parse(&doc).unwrap();
        assert_eq!(
            synced_idx.paragraphs[2].final_text,
            "Fig. 1 | Second caption first."
        );
        assert_eq!(
            synced_idx.paragraphs[3].final_text,
            "Table 1 | Out-of-order table."
        );
        assert_eq!(
            synced_idx.paragraphs[4].final_text,
            "Eq. (1) | Out-of-order eq."
        );
        assert_eq!(
            synced_idx.paragraphs[5].final_text,
            "Compare Fig. 1, Table 1, and Eq. (1)."
        );

        let (doc, lf) = link_figure_xrefs_with_opts(&doc, FigureScope::Main, &xref_opts).unwrap();
        assert_eq!(lf.captions_linked, 1);
        assert_eq!(lf.prose_refs_linked, 1);
        let (doc, lt) = link_table_xrefs_with_opts(&doc, TableScope::Main, &xref_opts).unwrap();
        assert_eq!(lt.captions_linked, 1);
        assert_eq!(lt.prose_refs_linked, 1);
        let (doc, le) = link_equation_xrefs_with_opts(&doc, &xref_opts).unwrap();
        assert_eq!(le.equations_linked, 1);
        assert_eq!(le.prose_refs_linked, 1);

        let scheme_opts = XrefOptions {
            custom_label: Some("Scheme".to_string()),
            ..Default::default()
        };
        let (doc, ls) =
            sync_figures_auto_with_opts(&doc, FigureScope::Main, &opts, &scheme_opts).unwrap();
        assert_eq!(ls.figures_detected, 1);
        let scheme_idx = DocumentIndex::parse(&doc).unwrap();
        assert_eq!(
            scheme_idx.paragraphs[6].final_text,
            "Scheme 1 | Custom label caption."
        );
        assert_eq!(
            scheme_idx.paragraphs[7].final_text,
            "See Scheme 1 for synthesis."
        );
        let (doc, ll) = link_figure_xrefs_with_opts(&doc, FigureScope::Main, &scheme_opts).unwrap();
        verify_well_formed_xml(&doc).unwrap();
        assert_eq!(ll.captions_linked, 1);
        assert_eq!(ll.prose_refs_linked, 1);
        assert!(doc.contains("Filler paragraph without digits or labels."));
        assert!(doc.contains("Filler with 2024 digits only."));
    }

    #[test]
    fn sync_native_xrefs_refreshes_pageref_across_page_breaks_and_flags_broken() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            // Page 1: intro + PAGEREF checks
            r#"<w:p>"#,
            r#"<w:bookmarkStart w:id="1" w:name="_BmIntro"/><w:r><w:t xml:space="preserve">Intro section. </w:t></w:r><w:bookmarkEnd w:id="1"/>"#,
            r#"<w:r><w:t xml:space="preserve">See page </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _BmFig2 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>9</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t xml:space="preserve">, same-page </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _BmIntro \p \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>stale</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t xml:space="preserve">, rel-next </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF "_BmTbl3" \p </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>above</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t xml:space="preserve">, missing </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _MissingBm \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>7</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p>"#,
            // Page break -> Page 2 (<w:br w:type="page"/>)
            r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#,
            // Leading <w:lastRenderedPageBreak/> right after manual <w:br/> must NOT double-increment to Page 3;
            // bookmark precedes <w:lastRenderedPageBreak/> inside this paragraph and still lands on Page 2.
            r#"<w:p><w:bookmarkStart w:id="2" w:name="_BmFig2"/><w:r><w:lastRenderedPageBreak/><w:t>Fig. 2 | Trend on page 2.</w:t></w:r><w:bookmarkEnd w:id="2"/></w:p>"#,
            // Page 3 via <w:pageBreakBefore/> + Table 3
            r#"<w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:bookmarkStart w:id="3" w:name="_BmTbl3"/><w:r><w:t>Table 3 | Summary on page 3.</w:t></w:r><w:bookmarkEnd w:id="3"/></w:p>"#,
            // Page 4 via soft <w:lastRenderedPageBreak/> mid-paragraph
            r#"<w:p><w:r><w:t>Tail of page 3. </w:t><w:lastRenderedPageBreak/><w:t>Start of page 4. </w:t></w:r><w:bookmarkStart w:id="4" w:name="_BmSec4"/><w:r><w:t>Appendix</w:t></w:r><w:bookmarkEnd w:id="4"/></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Appendix page: </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _BmSec4 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>p. 1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );

        let (updated, rep) = sync_native_xrefs(&doc).unwrap();
        verify_well_formed_xml(&updated).unwrap();
        assert_eq!(rep.seq_updated, 0);
        assert_eq!(rep.ref_updated, 0);
        assert_eq!(rep.pageref_updated, 4);
        assert_eq!(rep.broken_refs.len(), 1);
        assert!(rep.broken_refs[0].reason.contains("_MissingBm"));

        let idx = DocumentIndex::parse(&updated).unwrap();
        let p0 = &idx.paragraphs[0].final_text;
        assert!(p0.contains("See page 2,"), "p0: {p0}");
        assert!(p0.contains("same-page above,"), "p0: {p0}");
        assert!(p0.contains("rel-next on page 3,"), "p0: {p0}");
        assert!(idx.paragraphs[5].final_text.contains("Appendix page: p. 4"));
    }

    #[test]
    fn find_orphan_captions_detects_unreferenced_figures_tables_equations() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            // Body cites Fig. 1a, Figs. 2-3, Table 1, Eq. (1), and native REF to _RefEq2, plus prose-verb false caption trap.
            r#"<w:p><w:r><w:t>Results in Fig. 1a and Figs. 2–3 confirm Table 1 and Eq. (1).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Figure 1 shows the workflow and must not be flagged as an orphan caption.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Also see </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _RefEq2 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(2)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // Referenced captions
            r#"<w:p><w:r><w:t>Figure 1. Referenced workflow.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Figure 2. Referenced range start.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Figure 3. Referenced range end.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table 1. Referenced parameters.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Eq. (1) | Referenced prose equation.</w:t></w:r></w:p>"#,
            r#"<w:p><w:bookmarkStart w:id="10" w:name="_RefEq2"/><w:r><w:t>Eq. (2) | Referenced by bookmark field.</w:t></w:r><w:bookmarkEnd w:id="10"/></w:p>"#,
            // Unreferenced / orphan captions (Figure 4, Extended Data Fig. 1, 表 2, Eq. (3))
            r#"<w:p><w:r><w:t>Figure 4. Orphan main figure.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Extended Data Fig. 1 | Orphan ED figure.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>表 2 孤立中文表格标题</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><m:oMathPara><m:oMath><m:eqArr><m:e><m:r><m:t>z=w</m:t></m:r><m:r><m:t>#(3)</m:t></m:r></m:e></m:eqArr></m:oMath></m:oMathPara></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );

        let idx = DocumentIndex::parse(doc).unwrap();
        let orphans = find_orphan_captions(doc, &idx);
        assert_eq!(orphans.len(), 4, "orphans: {orphans:?}");
        assert_eq!(orphans[0].kind, "figure");
        assert!(orphans[0].label.contains("Figure 4"));
        assert_eq!(orphans[1].kind, "figure");
        assert!(orphans[1].label.contains("Extended Data Figure 1"));
        assert_eq!(orphans[2].kind, "table");
        assert!(orphans[2].label.contains("Table 2"));
        assert_eq!(orphans[3].kind, "equation");
        assert!(orphans[3].label.contains("Eq. (3)"));
    }

    #[test]
    fn insert_numbered_equation_supports_section_aware_tabs_table_seq_and_xmlns_m() {
        // Multi-section doc WITHOUT xmlns:m on <w:document>, preserving mc:Ignorable.
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
            r#"<w:p><w:r><w:t>Portrait intro.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:pPr></w:p>"#,
            r#"<w:p><w:r><w:t>Landscape section.</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );

        // 1. Tabs layout in portrait section (11906 - 2880 = 9026 -> center 4513, right 9026).
        let (doc_tabs, rep_tabs) = insert_numbered_equation(
            doc,
            &ParaSelector::Index(0),
            false,
            r"E = mc^2",
            &NumberedEqOptions {
                layout: NumberedEqLayout::Tabs,
                label: Some("1".to_string()),
                seq: false,
            },
        )
        .unwrap();
        verify_well_formed_xml(&doc_tabs).unwrap();
        assert_eq!(rep_tabs.printable_width_dxa, 9026);
        assert_eq!(rep_tabs.label, "(1)");
        assert!(
            doc_tabs.contains(
                r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math""#
            )
        );
        assert!(doc_tabs.contains(r#"mc:Ignorable="w14""#));
        assert!(doc_tabs.contains(r#"<w:tab w:val="center" w:pos="4513"/>"#));
        assert!(doc_tabs.contains(r#"<w:tab w:val="right" w:pos="9026"/>"#));
        assert!(doc_tabs.contains("<m:oMath>"));
        assert!(!doc_tabs.contains("<w:ins><m:oMath"));

        // 2. Table layout with --seq in landscape section (16838 - 2880 = 13958 -> 2093/9772/2093).
        let (doc_tbl, rep_tbl) = insert_numbered_equation(
            &doc_tabs,
            &ParaSelector::Anchor("Landscape section".to_string()),
            false,
            r"\frac{a}{b}",
            &NumberedEqOptions {
                layout: NumberedEqLayout::Table,
                label: None,
                seq: true,
            },
        )
        .unwrap();
        verify_well_formed_xml(&doc_tbl).unwrap();
        assert_eq!(rep_tbl.printable_width_dxa, 13958);
        assert_eq!(rep_tbl.layout, "table");
        assert!(rep_tbl.seq);
        assert!(rep_tbl.bookmark_name.is_some());
        assert!(doc_tbl.contains(r#"<w:tblW w:w="13958" w:type="dxa"/>"#));
        assert!(
            doc_tbl.contains(
                r#"<w:gridCol w:w="2093"/><w:gridCol w:w="9772"/><w:gridCol w:w="2093"/>"#
            )
        );
        assert!(doc_tbl.contains(r#"<w:vAlign w:val="center"/>"#));
        assert!(doc_tbl.contains("SEQ Equation \\* ARABIC"));
        let idx_final = DocumentIndex::parse(&doc_tbl).unwrap();
        assert!(idx_final.ignorable_ok);
    }

    #[test]
    fn insert_numbered_equation_subtracts_gutter_and_centers_table_layout() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Section 0 intro.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1304" w:bottom="1440" w:left="1304" w:gutter="284"/></w:sectPr></w:pPr></w:p>"#,
            r#"<w:p><w:r><w:t>Section 1 landscape.</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:gutter="500"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );

        // Sec 0: 11906 - 1304 - 1304 - 284 = 9014 -> tabs at 4507 / 9014
        let (doc_tabs, rep_tabs) = insert_numbered_equation(
            doc,
            &ParaSelector::Index(0),
            false,
            r"a^2 + b^2 = c^2",
            &NumberedEqOptions {
                layout: NumberedEqLayout::Tabs,
                label: Some("1".to_string()),
                seq: false,
            },
        )
        .unwrap();
        verify_well_formed_xml(&doc_tabs).unwrap();
        assert_eq!(rep_tabs.printable_width_dxa, 9014);
        assert!(doc_tabs.contains(r#"<w:tab w:val="center" w:pos="4507"/>"#));
        assert!(doc_tabs.contains(r#"<w:tab w:val="right" w:pos="9014"/>"#));

        // Sec 0 table layout: 9014 -> 1352 / 6310 / 1352 and centered in strict CT_TblPr order
        let (doc_tbl0, rep_tbl0) = insert_numbered_equation(
            &doc_tabs,
            &ParaSelector::Index(0),
            false,
            r"y = mx + b",
            &NumberedEqOptions {
                layout: NumberedEqLayout::Table,
                label: Some("2".to_string()),
                seq: false,
            },
        )
        .unwrap();
        verify_well_formed_xml(&doc_tbl0).unwrap();
        assert_eq!(rep_tbl0.printable_width_dxa, 9014);
        assert!(doc_tbl0.contains(
            r#"<w:tblPr><w:tblW w:w="9014" w:type="dxa"/><w:jc w:val="center"/><w:tblBorders>"#
        ));
        assert!(
            doc_tbl0.contains(
                r#"<w:gridCol w:w="1352"/><w:gridCol w:w="6310"/><w:gridCol w:w="1352"/>"#
            )
        );

        // Sec 1: 16838 - 1440 - 1440 - 500 = 13458
        let (doc_tbl1, rep_tbl1) = insert_numbered_equation(
            &doc_tbl0,
            &ParaSelector::Anchor("Section 1 landscape".to_string()),
            false,
            r"F = ma",
            &NumberedEqOptions {
                layout: NumberedEqLayout::Table,
                label: Some("3".to_string()),
                seq: false,
            },
        )
        .unwrap();
        verify_well_formed_xml(&doc_tbl1).unwrap();
        assert_eq!(rep_tbl1.printable_width_dxa, 13458);
        assert!(doc_tbl1.contains(r#"<w:tblW w:w="13458" w:type="dxa"/><w:jc w:val="center"/>"#));
    }

    #[test]
    fn renumbers_cross_doc_mentions_simultaneously_without_cascading() {
        let sibling = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Extended Data Fig. 4 supports Main Fig. 3 and Figs. 1–2, plus 图3.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>See also Extended Data Figs. 4–6 and Table 2 (Extended Data Table 1).</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );

        let mapping = [(3usize, 1usize), (4, 2), (1, 3)];
        let (out_main, rep_main) = renumber_cross_doc_mentions(
            sibling,
            "figure",
            &mapping,
            &CrossDocRenumberOptions::default(),
        )
        .unwrap();
        verify_well_formed_xml(&out_main).unwrap();
        assert_eq!(rep_main.entity_kind, "figure");
        assert_eq!(rep_main.scope, "main");
        assert!(out_main.contains("Main Fig. 1"));
        assert!(out_main.contains("Figs. 2–3") || out_main.contains("Figs. 2\u{2013}3"));
        assert!(out_main.contains("图1"));
        // Extended Data mentions MUST stay untouched when scope is main
        assert!(out_main.contains("Extended Data Fig. 4"));
        assert!(out_main.contains("Extended Data Figs. 4–6"));

        let (out_ed, rep_ed) = renumber_cross_doc_mentions(
            &out_main,
            "Extended Data Fig.",
            &[(4, 2), (5, 3), (6, 4)],
            &CrossDocRenumberOptions::default(),
        )
        .unwrap();
        verify_well_formed_xml(&out_ed).unwrap();
        assert_eq!(rep_ed.scope, "extended_data");
        assert!(out_ed.contains("Extended Data Fig. 2"));
        assert!(
            out_ed.contains("Extended Data Figs. 2–4")
                || out_ed.contains("Extended Data Figs. 2\u{2013}4")
        );
        assert!(out_ed.contains("Table 2"));
    }

    #[test]
    fn extracts_and_syncs_front_matter_preserving_superscripts_and_target_root() {
        let src_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
            r#"<w:p w14:paraId="11111111"><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Updated Adaptive Solver Benchmark</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="22222222"><w:r><w:t>Alice Smith</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,*</w:t></w:r><w:r><w:t xml:space="preserve">, Bob Lee</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="33333333"><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>Ocean University, China</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="44444444"><w:r><w:t>*Correspondence to: alice@example.edu</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Abstract</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let tgt_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
            r#"<w:p w14:paraId="11111111"><w:pPr><w:pStyle w:val="CustomTitle"/></w:pPr><w:r><w:t>Old Benchmark Title</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="55555555"><w:r><w:t>Alice Smith1*, Bob Lee2</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Extended Data Fig. 1 | Caption stays intact.</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#
        );

        let chk = sync_front_matter_paragraphs(
            src_doc,
            tgt_doc,
            &FrontMatterSyncOptions {
                max_paras: 10,
                check_only: true,
            },
        )
        .unwrap();
        assert!(!chk.1.in_sync);
        assert_eq!(chk.1.diffs.len(), 4);

        let (synced, rep) =
            sync_front_matter_paragraphs(src_doc, tgt_doc, &FrontMatterSyncOptions::default())
                .unwrap();
        verify_well_formed_xml(&synced).unwrap();
        assert!(!rep.in_sync);
        assert_eq!(rep.updated_count, 2);
        assert_eq!(rep.inserted_count, 2);
        assert!(synced.contains(r#"mc:Ignorable="w14""#));
        assert!(synced.contains(r#"<w:pStyle w:val="CustomTitle"/>"#));
        assert!(synced.contains("Updated Adaptive Solver Benchmark"));
        assert!(synced.contains(r#"<w:vertAlign w:val="superscript"/>"#));
        assert!(synced.contains("Ocean University, China"));
        assert!(synced.contains("alice@example.edu"));
        assert!(synced.contains("Extended Data Fig. 1 | Caption stays intact."));

        let (resynced, rep2) = sync_front_matter_paragraphs(
            src_doc,
            &synced,
            &FrontMatterSyncOptions {
                max_paras: 10,
                check_only: true,
            },
        )
        .unwrap();
        assert_eq!(resynced, synced);
        assert!(rep2.in_sync);
    }

    #[test]
    fn front_matter_sync_never_swallows_source_or_deletes_target_body_prose_without_abstract() {
        // Repro (a): source body prose immediately after *Correspondence: (no Abstract heading)
        let src_no_abstract = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Shared Study Title</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Jane Doe</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,*</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>Ocean University, Qingdao</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:t>Climate Lab, Beijing</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>*Correspondence: jane.doe@example.edu</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>See Extended Data Fig. 1 and Extended Data Fig. 3a alongside Extended Data Figs. 1–2 and 4; main Fig. 3 and Supplementary Fig. 3 stay unchanged (fig3.png).</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );

        let src_snap = extract_front_matter(src_no_abstract, 12);
        assert_eq!(src_snap.entries.len(), 5);
        assert_eq!(src_snap.affiliations.len(), 2);
        assert!(src_snap.corresponding_author.is_some());
        assert!(!src_snap.entries.iter().any(|e| e.text.contains("fig3.png")));

        // Repro (b): target has Title + AuthorBlock + 1 Affiliation + non-boundary body prose (NO Abstract heading, NO Correspondence)
        let tgt_no_abstract = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Stale Companion Title</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Jane Doe1*</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>1Old University</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Companion body narrative starts right after affiliations and must never be treated as an extra affiliation or deleted.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Further sensitivity checks confirm robustness.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );

        let tgt_snap = extract_front_matter(tgt_no_abstract, 12);
        assert_eq!(tgt_snap.affiliations.len(), 1);
        assert!(
            !tgt_snap
                .entries
                .iter()
                .any(|e| e.text.contains("Companion body narrative"))
        );

        let (synced, rep) = sync_front_matter_paragraphs(
            src_no_abstract,
            tgt_no_abstract,
            &FrontMatterSyncOptions {
                max_paras: 12,
                check_only: false,
            },
        )
        .unwrap();
        verify_well_formed_xml(&synced).unwrap();
        assert_eq!(rep.removed_count, 0);
        assert!(!synced.contains("fig3.png"));
        assert!(synced.contains("Companion body narrative starts right after affiliations and must never be treated as an extra affiliation or deleted."));
        assert!(synced.contains("Further sensitivity checks confirm robustness."));
        assert!(synced.contains("Ocean University, Qingdao"));
        assert!(synced.contains("Climate Lab, Beijing"));
        assert!(synced.contains("jane.doe@example.edu"));
    }

    #[test]
    fn sync_toc_fields_populates_toc_tof_lot_with_levels_localized_labels_and_bookmarks() {
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="CustomH2"><w:name w:val="Custom Subhead"/><w:basedOn w:val="Normal"/><w:pPr><w:outlineLvl w:val="1"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Caption"><w:name w:val="caption"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TOC1"><w:name w:val="toc 1"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TOC2"><w:name w:val="toc 2"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TOC3"><w:name w:val="toc 3"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TableofFigures"><w:name w:val="table of figures"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14"><w:body>"#,
            // TOC 1-4, TOF ("图"), LOT ("Table")
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-4" \h \z \u </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Placeholder</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="1"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \h \z \c "图" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Placeholder</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \h \z \c "Table" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Placeholder</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#,
            // Page 2: Heading with existing _BmIntro + CustomH2 style + suppressed outlineLvl=9 trap + Chinese & English captions + prose trap
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:bookmarkStart w:id="1" w:name="_BmIntro"/><w:r><w:t>1. Overview</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="CustomH2"/></w:pPr><w:r><w:t>1.1 Subtopic</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="3"/></w:pPr><w:r><w:t>1.1.1.1 Deep Level Four</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:outlineLvl w:val="9"/></w:pPr><w:r><w:t>Demoted Body Paragraph</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table 1 shows prose verb and is not a caption.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图 1 核心流程</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>附图 1 补充附图不应混入主图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table 1 | Synthetic summary parameters.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let (synced, rep) = sync_toc_fields(doc, Some(styles)).unwrap();
        verify_well_formed_xml(&synced).unwrap();
        let idx = DocumentIndex::parse(&synced).unwrap();
        assert!(idx.ignorable_ok);
        assert!(idx.orphan_fld_chars.is_empty());
        assert!(idx.fields.iter().all(|f| f.balanced));

        assert_eq!(rep.toc_fields_found, 3);
        assert_eq!(rep.toc_fields_updated, 3);
        assert_eq!(rep.sdt_toc_fields_updated, 0);
        // 3 headings + 1 fig + 1 table = 5 entries
        assert_eq!(rep.entries_populated, 5);

        // Existing _BmIntro reused; new _Toc/_Ref bookmarks created for remaining 4
        assert!(synced.contains(r#"<w:hyperlink w:anchor="_BmIntro" w:history="1">"#));
        assert!(synced.contains("PAGEREF _BmIntro \\h"));
        assert!(synced.contains("1.1 Subtopic"));
        assert!(synced.contains("1.1.1.1 Deep Level Four"));
        assert!(synced.contains(r#"<w:pStyle w:val="TOC4"/>"#));
        assert!(!synced.contains("Demoted Body Paragraph</w:t></w:r><w:r><w:tab/>"));

        assert!(synced.contains("图 1 核心流程"));
        assert!(!synced.contains("附图 1 补充附图不应混入主图</w:t></w:r><w:r><w:tab/>"));
        assert!(
            synced.contains("Table 1 | Synthetic summary parameters.</w:t></w:r><w:r><w:tab/>")
        );
        assert!(
            !synced.contains(
                "Table 1 shows prose verb and is not a caption.</w:t></w:r><w:r><w:tab/>"
            )
        );

        // Page numbers reflect <w:br w:type="page"/> -> page 2
        assert!(synced.contains("<w:t>2</w:t>"));
        // Quiet-open: w:dirty="true" / w:dirty="1" stripped from synced TOC/TOF/LOT begin tags
        assert!(!synced.contains("w:dirty"));

        // Idempotency check
        let (synced2, rep2) = sync_toc_fields(&synced, Some(styles)).unwrap();
        assert_eq!(synced2, synced);
        assert_eq!(rep2.toc_fields_updated, 0);
        assert!(rep2.bookmarks_created.is_empty());
    }

    #[test]
    fn sync_toc_fields_and_native_xrefs_refresh_sdt_wrapped_toc_preserving_sdt_pr() {
        let sdt_pr = concat!(
            r#"<w:sdtPr>"#,
            r#"<w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="SimSun"/></w:rPr>"#,
            r#"<w:id w:val="778899"/>"#,
            r#"<w:docPartObj><w:docPartGallery w:val="Table of Contents"/><w:docPartUnique/></w:docPartObj>"#,
            r#"</w:sdtPr>"#,
        );
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14"><w:body>"#,
                r#"<w:sdt>{sdt_pr}<w:sdtContent>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="TOCHeading"/></w:pPr><w:r><w:t>Table of Contents</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="TOC1"/></w:pPr><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" \h \z \u </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Stale Entry ... 99</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                r#"</w:sdtContent></w:sdt>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. First Chapter</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>1.1 Second Page Section</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            sdt_pr = sdt_pr
        );

        let (synced, rep) = sync_toc_fields(&doc, None).unwrap();
        verify_well_formed_xml(&synced).unwrap();
        assert_eq!(rep.toc_fields_found, 1);
        assert_eq!(rep.toc_fields_updated, 1);
        assert_eq!(rep.sdt_toc_fields_updated, 1);
        assert_eq!(rep.entries_populated, 2);

        // <w:sdtPr> preserved byte-for-byte, TOCHeading preserved, stale entry replaced inside <w:sdtContent>
        assert!(synced.contains(sdt_pr));
        assert!(synced.contains(r#"<w:pStyle w:val="TOCHeading"/>"#));
        assert!(!synced.contains("Stale Entry ... 99"));
        assert!(synced.contains("1. First Chapter"));
        assert!(synced.contains("1.1 Second Page Section"));
        assert!(synced.contains(r#"<w:pStyle w:val="TOC1"/>"#));
        assert!(synced.contains(r#"<w:pStyle w:val="TOC2"/>"#));

        // Now insert an extra page break before 1. First Chapter so pages shift from 1,2 -> 2,3,
        // and verify sync_native_xrefs refreshes PAGEREF inside <w:sdtContent> while keeping <w:sdtPr> intact!
        let shifted = synced.replacen(
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/>"#,
            r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p><w:p><w:pPr><w:pStyle w:val="Heading1"/>"#,
            1,
        );
        let (native_refreshed, xref_rep) = sync_native_xrefs(&shifted).unwrap();
        verify_well_formed_xml(&native_refreshed).unwrap();
        assert_eq!(xref_rep.pageref_updated, 2);
        assert!(xref_rep.broken_refs.is_empty());
        assert!(native_refreshed.contains(sdt_pr));
        let idx = DocumentIndex::parse(&native_refreshed).unwrap();
        assert!(idx.fields.iter().all(|f| f.balanced));
        assert!(idx.orphan_fld_chars.is_empty());
    }

    #[test]
    fn sync_figures_and_tables_preserve_non_breaking_hyphen_chapter_labels() {
        let fig_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>详见图2&#x2011;1、图2&#x2011;2、图2&#x2011;3以及图3&#x2011;1和图3&#x2011;2与图3-3。</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图2&#x2011;1 第一幅图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图2&#x2011;2 第二幅图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图2&#x2011;3 第三幅图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图3&#x2011;1 第四幅图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图3&#x2011;2 第五幅图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图3-3 第六幅图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图4</w:t><w:noBreakHyphen/><w:t>1 节点断行符图注</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(fig_doc).unwrap();
        let blocks = detect_figure_blocks(fig_doc, &idx, FigureScope::Main).unwrap();
        let labels: Vec<&str> = blocks.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["2-1", "2-2", "2-3", "3-1", "3-2", "3-3", "4-1"]
        );

        let (synced, sync_rep) = sync_figures_auto_with_opts(
            fig_doc,
            FigureScope::Main,
            &EditOptions::default(),
            &XrefOptions::default(),
        )
        .unwrap();
        assert_eq!(sync_rep.numbering_mode, "chapter");
        assert_eq!(sync_rep.figures_detected, 7);
        assert_eq!(sync_rep.replacements, 0);
        assert_eq!(synced, fig_doc);

        // Removing 图2‑2 causes 图2‑3 -> 图2‑2 while preserving U+2011 and never truncating chapter.
        let gap_fig_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>Compare Fig. 2&#x2011;1, Fig. 2&#x2011;3, Table 2&#x2011;1, Table 2&#x2011;3, and Eq. (2&#x2011;4).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图2&#x2011;1 样本甲</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>图2&#x2011;3 样本丙</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>表2&#x2011;1 参数甲</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>表2&#x2011;3 参数丙</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><m:oMathPara><m:oMath><m:eqArr><m:e><m:r><m:t>x=1</m:t></m:r><m:r><m:t>#(2&#x2011;1)</m:t></m:r></m:e></m:eqArr></m:oMath></m:oMathPara></w:p>"#,
            r#"<w:p><m:oMathPara><m:oMath><m:eqArr><m:e><m:r><m:t>y=2</m:t></m:r><m:r><m:t>#(2&#x2011;4)</m:t></m:r></m:e></m:eqArr></m:oMath></m:oMathPara></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let (after_fig, fig_rep) = sync_figures_auto_with_opts(
            gap_fig_doc,
            FigureScope::Main,
            &EditOptions::default(),
            &XrefOptions::default(),
        )
        .unwrap();
        assert_eq!(
            fig_rep.label_mapping,
            vec![
                ("2-1".to_string(), "2-1".to_string()),
                ("2-3".to_string(), "2-2".to_string())
            ]
        );
        assert!(after_fig.contains("图2\u{2011}2 样本丙"));
        assert!(after_fig.contains("Fig. 2\u{2011}2"));

        let (after_tbl, tbl_rep) = sync_tables_auto_with_opts(
            &after_fig,
            TableScope::Main,
            &EditOptions::default(),
            &XrefOptions::default(),
        )
        .unwrap();
        assert_eq!(
            tbl_rep.label_mapping,
            vec![
                ("2-1".to_string(), "2-1".to_string()),
                ("2-3".to_string(), "2-2".to_string())
            ]
        );
        assert!(after_tbl.contains("表2\u{2011}2 参数丙"));
        assert!(after_tbl.contains("Table 2\u{2011}2"));

        let (after_eq, eq_rep) = sync_equations_auto_with_opts(
            &after_tbl,
            &EditOptions::default(),
            &XrefOptions::default(),
        )
        .unwrap();
        assert_eq!(
            eq_rep.label_mapping,
            vec![
                ("2-1".to_string(), "2-1".to_string()),
                ("2-4".to_string(), "2-2".to_string())
            ]
        );
        assert!(after_eq.contains("Eq. (2\u{2011}2)"));

        // Linking xrefs on U+2011 labels must not panic on UTF-8 boundaries.
        let (linked_fig, lf_rep) = link_figure_xrefs(&after_eq, FigureScope::Main).unwrap();
        assert_eq!(lf_rep.captions_linked, 2);
        let (linked_tbl, lt_rep) = link_table_xrefs(&linked_fig, TableScope::Main).unwrap();
        assert_eq!(lt_rep.captions_linked, 2);
        let (linked_eq, le_rep) = link_equation_xrefs(&linked_tbl).unwrap();
        assert_eq!(le_rep.equations_linked, 2);
        verify_well_formed_xml(&linked_eq).unwrap();
    }

    #[test]
    fn find_orphan_captions_populates_non_empty_equation_snippet_fallback() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>Unreferenced equations follow.</w:t></w:r></w:p>"#,
            r#"<w:p><m:oMathPara><m:oMath><m:eqArr><m:e><m:r><m:t>a+b=c</m:t></m:r><m:r><m:t>#(3)</m:t></m:r></m:e></m:eqArr></m:oMath></m:oMathPara></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><m:oMath><m:r><m:t>E=mc</m:t></m:r></m:oMath></w:p></w:tc><w:tc><w:p><w:r><w:t>(4)</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><m:oMathPara><m:oMath><m:eqArr><m:e><m:r><m:t>#(5)</m:t></m:r></m:e></m:eqArr></m:oMath></m:oMathPara></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let orphans = find_orphan_captions(doc, &idx);
        assert_eq!(orphans.len(), 3, "orphans: {orphans:?}");
        for o in &orphans {
            assert_eq!(o.kind, "equation");
            assert!(!o.snippet.trim().is_empty(), "empty snippet for {o:?}");
        }
        assert!(orphans[0].snippet.contains("a+b=c#(3)"));
        assert_eq!(orphans[1].snippet, "(4)");
        assert!(orphans[2].snippet.contains("#(5)"));
    }

    #[test]
    fn link_xrefs_preserves_multi_run_formatting_in_captions_and_prose() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p>"#,
            r#"<w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve">Lead </w:t></w:r>"#,
            r#"<w:r><w:t xml:space="preserve">see Fig. 1 </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t>italic</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t xml:space="preserve"> mono</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"<w:p><w:ins w:id="9" w:author="Alice" w:date="2026-12-01T00:00:00Z">"#,
            r#"<w:r><w:t xml:space="preserve">Also Eq. (1) with </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t>p</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>*</w:t></w:r>"#,
            r#"</w:ins></w:p>"#,
            r#"<w:p>"#,
            r#"<w:r><w:rPr><w:b/></w:rPr><w:t>Fig. 1</w:t></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> | Mean </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t>p</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>*</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t xml:space="preserve"> ref</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"<w:p>"#,
            r#"<w:r><w:rPr><w:b/></w:rPr><w:t>Eq. (1)</w:t></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> | Balance </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t>eq</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let (linked_fig, fig_rep) = link_figure_xrefs(doc, FigureScope::Main).unwrap();
        assert_eq!(fig_rep.captions_linked, 1);
        assert_eq!(fig_rep.prose_refs_linked, 1);
        let (linked_all, eq_rep) = link_equation_xrefs(&linked_fig).unwrap();
        assert_eq!(eq_rep.equations_linked, 1);
        assert_eq!(eq_rep.prose_refs_linked, 1);

        let idx = crate::track::assert_clean_ins_xml(&linked_all, "xref_multi_run_styles");
        assert!(idx.fields.iter().all(|f| f.balanced));

        // Prose trailing runs keep plain/italic/vertAlign/font rather than flattening to Lead's <w:b/>.
        assert!(linked_all.contains(r#"<w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve">Lead </w:t></w:r><w:r><w:t xml:space="preserve">see </w:t></w:r>"#));
        assert!(linked_all.contains(r#"<w:r><w:t>Fig. 1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> </w:t></w:r><w:r><w:rPr><w:i/></w:rPr><w:t>italic</w:t></w:r>"#));
        assert!(linked_all.contains(
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r>"#
        ));
        assert!(linked_all.contains(r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t xml:space="preserve"> mono</w:t></w:r>"#));

        // Caption trailing runs keep plain/italic/vertAlign/font rather than flattening to Fig. 1's <w:b/>.
        assert!(linked_all.contains(r#"<w:r><w:t xml:space="preserve"> | Mean </w:t></w:r><w:r><w:rPr><w:i/></w:rPr><w:t>p</w:t></w:r>"#));
        assert!(linked_all.contains(
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>*</w:t></w:r>"#
        ));
        assert!(linked_all.contains(r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t xml:space="preserve"> ref</w:t></w:r>"#));
        assert!(linked_all.contains(r#"<w:r><w:t xml:space="preserve"> | Balance </w:t></w:r><w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t>eq</w:t></w:r>"#));
        assert!(linked_all.contains(r#"<w:r><w:rPr><w:i/></w:rPr><w:t>p</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>*</w:t></w:r>"#));
    }

    #[test]
    fn build_field_display_replacement_preserves_rpr_change_and_interleaved_anchors() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body><w:p>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> REF _Ref1 \h </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:commentRangeStart w:id="5"/>"#,
            r#"<w:bookmarkStart w:id="9" w:name="KeepMe"/>"#,
            r#"<w:r w:rsidR="00AA11BB"><w:rPr><w:b/><w:rPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr><w:t>Fig. 1</w:t></w:r>"#,
            r#"<w:bookmarkEnd w:id="9"/>"#,
            r#"<w:commentRangeEnd w:id="5"/>"#,
            r#"<w:r><w:rPr><w:rStyle w:val="CommentReference"/></w:rPr><w:commentReference w:id="5"/></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let (span, repl) = build_field_display_replacement(doc, &idx.fields[0], "Fig. 2").unwrap();
        let mut patches = PatchSet::new();
        patches.replace(span, repl);
        let updated = patches.apply(doc).unwrap();

        assert!(updated.contains(r#"<w:commentRangeStart w:id="5"/>"#));
        assert!(updated.contains(r#"<w:commentRangeEnd w:id="5"/>"#));
        assert!(updated.contains(r#"<w:commentReference w:id="5"/>"#));
        assert!(updated.contains(r#"<w:bookmarkStart w:id="9" w:name="KeepMe"/>"#));
        assert!(updated.contains(r#"<w:bookmarkEnd w:id="9"/>"#));
        assert!(updated.contains(
            r#"<w:rPr><w:b/><w:rPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr><w:t>Fig. 2</w:t>"#
        ));

        // Self-closing <w:rPr/> + <mc:Fallback> must not leak fallback <w:rPr>.
        let doc_self = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body><w:p>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> REF _Ref2 \h </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<mc:AlternateContent><mc:Choice Requires="w14"><w:r><w:rPr/><w:t>Table 1</w:t></w:r></mc:Choice>"#,
            r#"<mc:Fallback><w:r><w:rPr><w:i/></w:rPr><w:t>Table 1</w:t></w:r></mc:Fallback></mc:AlternateContent>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let idx_self = DocumentIndex::parse(doc_self).unwrap();
        let (sp_self, repl_self) =
            build_field_display_replacement(doc_self, &idx_self.fields[0], "Table 3").unwrap();
        let mut p_self = PatchSet::new();
        p_self.replace(sp_self, repl_self);
        let out_self = p_self.apply(doc_self).unwrap();
        assert!(out_self.contains(
            r#"<mc:Choice Requires="w14"><w:r><w:rPr/><w:t>Table 3</w:t></w:r></mc:Choice>"#
        ));
        assert!(out_self.contains(
            r#"<mc:Fallback><w:r><w:rPr><w:i/></w:rPr><w:t>Table 1</w:t></w:r></mc:Fallback>"#
        ));
    }

    fn build_synthetic_xref_benchmark_doc(para_count: usize) -> String {
        let mut xml = String::with_capacity(para_count * 260);
        xml.push_str(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        );
        // TOC gallery SDT with a multi-paragraph TOC field containing PAGEREF entries.
        xml.push_str(
            r#"<w:sdt><w:sdtPr><w:docPartObj><w:docPartGallery w:val="Table of Contents"/></w:docPartObj></w:sdtPr><w:sdtContent>"#,
        );
        xml.push_str(
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Contents</w:t></w:r></w:p>"#,
        );
        for k in 1..=5 {
            xml.push_str(&format!(
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _RefFig{k} \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>{k}</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            ));
        }
        xml.push_str(
            r#"<w:p><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p></w:sdtContent></w:sdt>"#,
        );

        let mut fig_num = 0usize;
        let mut tbl_num = 0usize;
        let mut eq_num = 0usize;
        let mut bm_id = 100usize;

        for i in 0..para_count {
            if i % 50 == 10 {
                fig_num += 1;
                bm_id += 1;
                xml.push_str(&format!(
                    r#"<w:p><w:bookmarkStart w:id="{bm_id}" w:name="_RefFig{fig_num}"/><w:r><w:t xml:space="preserve">Figure </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ Figure \* ARABIC </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>{fig_num}</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>. Synthetic figure caption {fig_num}.</w:t></w:r><w:bookmarkEnd w:id="{bm_id}"/></w:p>"#,
                ));
            } else if i % 50 == 25 {
                tbl_num += 1;
                bm_id += 1;
                xml.push_str(&format!(
                    r#"<w:p><w:bookmarkStart w:id="{bm_id}" w:name="_RefTbl{tbl_num}"/><w:r><w:t xml:space="preserve">Table </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ Table \* ARABIC </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>{tbl_num}</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>. Synthetic table caption {tbl_num}.</w:t></w:r><w:bookmarkEnd w:id="{bm_id}"/></w:p>"#,
                ));
                xml.push_str(
                    r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                );
            } else if i % 50 == 40 {
                eq_num += 1;
                bm_id += 1;
                xml.push_str(&format!(
                    r#"<w:p><w:bookmarkStart w:id="{bm_id}" w:name="_GoBack"/><w:bookmarkEnd w:id="{bm_id}"/><w:bookmarkStart w:id="{next_id}" w:name="_RefEq{eq_num}"/><w:r><w:t>Eq. ({eq_num}) | Synthetic equation {eq_num}.</w:t></w:r><w:bookmarkEnd w:id="{next_id}"/></w:p>"#,
                    next_id = bm_id + 1,
                ));
                bm_id += 1;
            } else if i % 2 == 0 {
                // Dense citation/reference fields in prose.
                let ref_target = if fig_num > 0 && fig_num % 2 == 1 {
                    format!("_RefFig{fig_num}")
                } else {
                    "_RefOther".to_string()
                };
                xml.push_str(&format!(
                    r#"<w:p><w:r><w:t xml:space="preserve">Body prose paragraph {i} citing </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF {ref_target} \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>ref</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> and </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[1]</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                ));
            } else if i % 49 == 0 {
                xml.push_str(&format!(
                    r#"<w:sdt><w:sdtPr/><w:sdtContent><w:p><w:r><w:t>Content control paragraph {i}.</w:t></w:r></w:p></w:sdtContent></w:sdt>"#,
                ));
            } else {
                xml.push_str(&format!(
                    r#"<w:p><w:r><w:t>Plain manuscript paragraph {i} without captions.</w:t></w:r></w:p>"#,
                ));
            }
        }
        xml.push_str(r#"<w:sectPr/></w:body></w:document>"#);
        xml
    }

    #[test]
    fn find_orphan_captions_handles_toc_fields_sdt_nested_tables_multiparagraph_fields_and_goback()
    {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            // 1. TOC gallery SDT with a multi-paragraph TOC field containing PAGEREF to _RefFig1 (must NOT count as a body ref).
            r#"<w:sdt><w:sdtPr><w:docPartObj><w:docPartGallery w:val="Table of Contents"/></w:docPartObj></w:sdtPr><w:sdtContent>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Figure 1. Table 1. Eq. (1)</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _RefFig1 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"</w:sdtContent></w:sdt>"#,
            // 2. TOF and LOT fields referencing _RefTbl1 and _RefEq1 (must NOT count as body refs).
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOF \c "Figure" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Figure 1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> LOT \c "Table" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _RefTbl1 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Table 1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // 3. Multi-paragraph protected ADDIN field mentioning Figure 1 and Table 1 (must NOT count as body ref or caption).
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Figure 1. Protected line 1.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table 1. Protected line 2.</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // 4. Genuine body prose referencing Figure 2 and Eq. (2) via native REF.
            r#"<w:p><w:r><w:t xml:space="preserve">See Figure 2 and </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _RefEq2 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(2)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // 5. Captions:
            //    - Figure 1 (orphan)
            r#"<w:p><w:bookmarkStart w:id="1" w:name="_RefFig1"/><w:r><w:t>Figure 1. Orphan main figure.</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
            //    - Figure 2 (referenced)
            r#"<w:p><w:r><w:t>Figure 2. Referenced main figure.</w:t></w:r></w:p>"#,
            //    - Table 1 (orphan) followed by a body-level table containing a nested table
            r#"<w:p><w:bookmarkStart w:id="2" w:name="_RefTbl1"/><w:r><w:t>Table 1. Orphan table with nested child.</w:t></w:r><w:bookmarkEnd w:id="2"/></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Outer cell</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Nested cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:tc></w:tr></w:tbl>"#,
            //    - Eq. (1) with leading _GoBack bookmark (orphan)
            r#"<w:p><w:bookmarkStart w:id="3" w:name="_GoBack"/><w:bookmarkEnd w:id="3"/><w:bookmarkStart w:id="4" w:name="_RefEq1"/><w:r><w:t>Eq. (1) | Orphan equation with _GoBack.</w:t></w:r><w:bookmarkEnd w:id="4"/></w:p>"#,
            //    - Eq. (2) with leading _GoBack bookmark + real bookmark referenced by body REF
            r#"<w:p><w:bookmarkStart w:id="5" w:name="_GoBack"/><w:bookmarkEnd w:id="5"/><w:bookmarkStart w:id="6" w:name="_RefEq2"/><w:r><w:t>Eq. (2) | Referenced equation with _GoBack.</w:t></w:r><w:bookmarkEnd w:id="6"/></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );

        let idx = DocumentIndex::parse(doc).unwrap();
        let eq_blocks = detect_equation_blocks(doc, &idx).unwrap();
        assert_eq!(eq_blocks.len(), 2);
        assert_eq!(eq_blocks[0].bookmark_name.as_deref(), Some("_RefEq1"));
        assert_eq!(eq_blocks[1].bookmark_name.as_deref(), Some("_RefEq2"));

        let tbl_blocks =
            detect_table_blocks_with_opts(doc, &idx, TableScope::Main, &XrefOptions::default())
                .unwrap();
        assert_eq!(tbl_blocks.len(), 1);
        assert!(
            tbl_blocks[0].table_idx.is_some(),
            "Table 1 must claim outer body-level table: {tbl_blocks:?}"
        );

        SDT_SPAN_PARSE_CALLS.with(|c| c.set(0));
        let orphans = find_orphan_captions(doc, &idx);
        let sdt_parse_calls = SDT_SPAN_PARSE_CALLS.with(|c| c.get());
        assert_eq!(
            sdt_parse_calls, 1,
            "find_orphan_captions must parse SDT spans at most once, got {sdt_parse_calls}"
        );

        let labels: Vec<&str> = orphans.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["Figure 1", "Table 1", "Eq. (1)"],
            "unexpected orphans: {orphans:?}"
        );
    }

    #[test]
    fn find_orphan_captions_scaling_benchmark() {
        for &(n, expected_orphans) in &[(500usize, 25usize), (1000, 50), (2000, 100), (4000, 200)] {
            let xml = build_synthetic_xref_benchmark_doc(n);
            let idx = DocumentIndex::parse(&xml).unwrap();
            SDT_SPAN_PARSE_CALLS.with(|c| c.set(0));
            let start = std::time::Instant::now();
            let orphans = find_orphan_captions(&xml, &idx);
            let elapsed = start.elapsed();
            let sdt_parse_calls = SDT_SPAN_PARSE_CALLS.with(|c| c.get());
            assert_eq!(sdt_parse_calls, 1);
            assert_eq!(orphans.len(), expected_orphans);
            eprintln!(
                "BENCH n={n} paras={} fields={} tables={} bookmarks={} orphans={} sdt_parses={sdt_parse_calls} elapsed_ms={:.3}",
                idx.paragraphs.len(),
                idx.fields.len(),
                idx.tables.len(),
                idx.bookmarks.len(),
                orphans.len(),
                elapsed.as_secs_f64() * 1000.0
            );
        }
    }

    fn build_synthetic_sync_scaling_doc(para_count: usize) -> String {
        let seq_fig_count = (para_count / 120).max(1);
        let seq_tbl_count = (para_count / 120).max(1);
        let heading_bm_count = (para_count / 60).max(1);
        let zotero_bm_count = ((para_count * 4) / 30).max(1);
        let non_seq_total = ((para_count * 450) / 3000).max(2 + zotero_bm_count);
        let ref_field_count = non_seq_total - 2 - zotero_bm_count;

        let mut xml = String::with_capacity(para_count * 180);
        xml.push_str(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        );
        // 2 caption TOC fields (Figure and Table).
        xml.push_str(
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \h \z \c "Figure" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>List of Figures</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        );
        xml.push_str(
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \h \z \c "Table" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>List of Tables</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        );

        let mut bm_id = 1usize;
        let mut emitted_paras = 2usize;

        for k in 1..=seq_fig_count {
            xml.push_str(&format!(
                r#"<w:p><w:bookmarkStart w:id="{bm_id}" w:name="_RefFig{k}"/><w:r><w:t xml:space="preserve">Figure </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ Figure \* ARABIC </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>999</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>. Synthetic figure caption {k}.</w:t></w:r><w:bookmarkEnd w:id="{bm_id}"/></w:p>"#,
            ));
            bm_id += 1;
            emitted_paras += 1;
        }

        for k in 1..=seq_tbl_count {
            xml.push_str(&format!(
                r#"<w:p><w:bookmarkStart w:id="{bm_id}" w:name="_RefTbl{k}"/><w:r><w:t xml:space="preserve">Table </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ Table \* ARABIC </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>999</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>. Synthetic table caption {k}.</w:t></w:r><w:bookmarkEnd w:id="{bm_id}"/></w:p>"#,
            ));
            bm_id += 1;
            emitted_paras += 1;
        }

        for k in 1..=heading_bm_count {
            xml.push_str(&format!(
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:bookmarkStart w:id="{bm_id}" w:name="_Toc{k}"/><w:r><w:t>Section {k}</w:t></w:r><w:bookmarkEnd w:id="{bm_id}"/></w:p>"#,
            ));
            bm_id += 1;
            emitted_paras += 1;
        }

        for k in 1..=zotero_bm_count {
            xml.push_str(&format!(
                r#"<w:p><w:bookmarkStart w:id="{bm_id}" w:name="ZOTERO_BREF_{k}"/><w:r><w:t xml:space="preserve">Citation prose {k} </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[{k}]</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:bookmarkEnd w:id="{bm_id}"/></w:p>"#,
            ));
            bm_id += 1;
            emitted_paras += 1;
        }

        for k in 1..=ref_field_count {
            let target = ((k - 1) % seq_fig_count) + 1;
            xml.push_str(&format!(
                r#"<w:p><w:r><w:t xml:space="preserve">See Figure </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _RefFig{target} \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>999</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>.</w:t></w:r></w:p>"#,
            ));
            emitted_paras += 1;
        }

        for i in emitted_paras..para_count {
            xml.push_str(&format!(
                r#"<w:p><w:r><w:t>Plain academic body paragraph {i} discussing experimental findings.</w:t></w:r></w:p>"#,
            ));
        }

        xml.push_str(r#"<w:sectPr/></w:body></w:document>"#);
        xml
    }

    #[test]
    fn bench_xref_and_toc_sync_scaling() {
        let xml = build_synthetic_sync_scaling_doc(3000);
        let idx = DocumentIndex::parse(&xml).unwrap();
        assert_eq!(idx.paragraphs.len(), 3000);
        assert_eq!(idx.fields.len(), 500);
        assert_eq!(idx.bookmarks.len(), 500);

        let mut xref_times_ms = Vec::with_capacity(5);
        let mut toc_times_ms = Vec::with_capacity(5);

        for _ in 0..5 {
            let t0 = std::time::Instant::now();
            let (synced, xref_rep) = sync_native_xrefs(&xml).unwrap();
            let xref_ms = t0.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(xref_rep.seq_updated, 50);
            assert_eq!(xref_rep.ref_updated, 48);
            xref_times_ms.push(xref_ms);

            let t1 = std::time::Instant::now();
            let (_toc_xml, toc_rep) =
                sync_toc_fields_with_opts(&synced, None, &TocSyncOptions::default()).unwrap();
            let toc_ms = t1.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(toc_rep.toc_fields_found, 2);
            assert_eq!(toc_rep.toc_fields_updated, 2);
            assert_eq!(toc_rep.entries_populated, 50);
            toc_times_ms.push(toc_ms);
        }

        xref_times_ms.sort_by(|a, b| a.total_cmp(b));
        toc_times_ms.sort_by(|a, b| a.total_cmp(b));
        eprintln!(
            "BENCH_SYNC_3000 paras={} fields={} bookmarks={} xref_median_ms={:.3} toc_median_ms={:.3} xref_runs={:?} toc_runs={:?}",
            idx.paragraphs.len(),
            idx.fields.len(),
            idx.bookmarks.len(),
            xref_times_ms[2],
            toc_times_ms[2],
            xref_times_ms,
            toc_times_ms
        );
    }

    #[test]
    fn sync_native_xrefs_preindexed_seq_bookmark_parity() {
        // Covers:
        // - bookmark with end_span = Some(...) wrapping a single SEQ field
        // - bookmark with end_span = Some(...) wrapping multiple SEQ fields (first in field_order wins)
        // - bookmark with end_span = None (unclosed bookmarkStart in same paragraph as SEQ)
        // - non-caption bookmarks (ZOTERO_BREF_*, _Toc*)
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:bookmarkStart w:id="1" w:name="_TocHeading1"/><w:r><w:t>Introduction</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
            r#"<w:p><w:bookmarkStart w:id="2" w:name="ZOTERO_BREF_abc"/><w:r><w:t>Citation</w:t></w:r><w:bookmarkEnd w:id="2"/></w:p>"#,
            // Single SEQ inside closed bookmark (becomes Figure 1)
            r#"<w:p><w:bookmarkStart w:id="3" w:name="_RefSingle"/><w:r><w:t xml:space="preserve">Figure </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ Figure \* ARABIC </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>99</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:bookmarkEnd w:id="3"/></w:p>"#,
            // Multiple SEQ fields inside one closed bookmark: Figure 2 then Table 1 -> lowest field_order (2) must win
            r#"<w:p><w:bookmarkStart w:id="4" w:name="_RefMulti"/><w:r><w:t xml:space="preserve">Figure </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ Figure \* ARABIC </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>88</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> / Table </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ Table \* ARABIC </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>77</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:bookmarkEnd w:id="4"/></w:p>"#,
            // Unclosed bookmark (end_span = None) in same paragraph as Figure 3
            r#"<w:p><w:bookmarkStart w:id="5" w:name="_RefOpen"/><w:r><w:t xml:space="preserve">Figure </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ Figure \* ARABIC </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>66</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // REF fields targeting all three caption bookmarks
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _RefSingle \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Figure 99</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _RefMulti \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Figure 88</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _RefOpen \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Figure 66</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );

        let (synced, rep) = sync_native_xrefs(doc).unwrap();
        assert_eq!(rep.seq_updated, 4);
        assert_eq!(rep.ref_updated, 3);
        assert!(rep.broken_refs.is_empty());

        let idx = DocumentIndex::parse(&synced).unwrap();
        let ref_displays: Vec<&str> = idx
            .fields
            .iter()
            .filter(|f| f.instr_text.contains("REF "))
            .map(|f| f.display_text.as_str())
            .collect();
        assert_eq!(ref_displays, vec!["Figure 1", "Figure 2", "Figure 3"]);
    }

    #[test]
    fn sync_toc_caption_discovery_shared_seq_map_parity() {
        // Covers multiple caption labels (Figure + Table), table captions inside <w:tbl>,
        // and paragraphs with non-SEQ fields that must not be misclassified as SEQ captions.
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \h \z \c "Figure" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>LOF</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \h \z \c "Table" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>LOT</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // Body Figure SEQ caption
            r#"<w:p><w:r><w:t xml:space="preserve">Figure </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ Figure \* ARABIC </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>. Body figure.</w:t></w:r></w:p>"#,
            // Table cell with SEQ Table caption (included because has_seq) + plain cell (excluded because in_table && !has_seq && !has_cap_style)
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t xml:space="preserve">Table </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ Table \* ARABIC </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>. Caption inside table.</w:t></w:r></w:p><w:p><w:r><w:t>Table 2. Plain cell text without SEQ or caption style.</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            // Paragraph with non-SEQ field only
            r#"<w:p><w:r><w:t xml:space="preserve">Prose with citation </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[1]</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );

        let (synced, rep) =
            sync_toc_fields_with_opts(doc, None, &TocSyncOptions::default()).unwrap();
        assert_eq!(rep.toc_fields_found, 2);
        assert_eq!(rep.toc_fields_updated, 2);
        assert_eq!(rep.entries_populated, 2);
        assert!(synced.contains("Figure 1. Body figure."));
        assert!(synced.contains("Table 1. Caption inside table."));
        assert!(
            !synced.contains(r#"<w:hyperlink w:anchor="_Ref100003""#),
            "plain table cell must not be promoted to caption entry"
        );
    }

    #[test]
    fn para_bookmark_index_priority_exclusion_and_span_fallback() {
        use wordx_span::{BookmarkSpan, ByteSpan, ParagraphSpan};

        let make_para = |index: usize, start: usize, end: usize| ParagraphSpan {
            index,
            span: ByteSpan { start, end },
            p_pr_end: None,
            in_table: false,
            in_textbox: false,
            table_idx: None,
            row_idx: None,
            col_idx: None,
            para_id: None,
            style: None,
            plain_text: String::new(),
            final_text: String::new(),
            original_text: String::new(),
            has_math: false,
            has_citations: false,
            has_revisions: false,
            has_comments: false,
            has_drawings: false,
            has_hidden_text: false,
        };
        let make_bm = |id: &str, name: &str, para_idx: Option<usize>, start: usize, end: usize| {
            BookmarkSpan {
                id: id.to_string(),
                name: name.to_string(),
                para_idx,
                start_span: ByteSpan { start, end },
                end_span: None,
            }
        };

        let p0 = make_para(0, 100, 200);
        let p1 = make_para(1, 200, 300);
        let p2 = make_para(2, 300, 400);
        let p3 = make_para(3, 400, 500);
        let p4 = make_para(4, 500, 600);

        let bookmarks = vec![
            // p0: _GoBack and empty must be ignored; priority order _Toc > _Ref > _Bm > other
            make_bm("1", "_GoBack", Some(0), 105, 110),
            make_bm("2", "", Some(0), 110, 115),
            make_bm("3", "CustomBm", Some(0), 115, 120),
            make_bm("4", "_BmFirst", Some(0), 120, 125),
            make_bm("5", "_RefFirst", Some(0), 125, 130),
            make_bm("6", "_TocWinner", Some(0), 130, 135),
            make_bm("7", "_TocLater", Some(0), 135, 140),
            // p1: only _GoBack and empty -> None
            make_bm("8", "_GoBack", Some(1), 210, 215),
            make_bm("9", "", Some(1), 215, 220),
            // p2: span-containment fallback when bm.para_idx differs from para.index (None or wrong para)
            make_bm("10", "_RefSpanFallback", None, 310, 320),
            // p3: tie-breaking between span-containment match (earlier bm_order) and para_idx match (later bm_order)
            make_bm("11", "_RefEarlierSpan", Some(99), 410, 420),
            make_bm("12", "_RefLaterParaIdx", Some(3), 425, 435),
            // p4: _Bm beats custom; custom alone still matches
            make_bm("13", "ZOTERO_BREF_only", Some(4), 510, 520),
        ];

        let bm_index = ParaBookmarkIndex::new(&bookmarks);
        assert_eq!(
            find_existing_para_bookmark(&bm_index, &p0),
            Some("_TocWinner")
        );
        assert_eq!(find_existing_para_bookmark(&bm_index, &p1), None);
        assert_eq!(
            find_existing_para_bookmark(&bm_index, &p2),
            Some("_RefSpanFallback")
        );
        assert_eq!(
            find_existing_para_bookmark(&bm_index, &p3),
            Some("_RefEarlierSpan")
        );
        assert_eq!(
            find_existing_para_bookmark(&bm_index, &p4),
            Some("ZOTERO_BREF_only")
        );
    }

    #[test]
    fn xref_and_toc_sync_scales_near_linearly() {
        let measure = |n: usize| -> (usize, usize, usize) {
            let xml = build_synthetic_sync_scaling_doc(n);
            XREF_BM_FIELD_CHECKS.with(|c| c.set(0));
            let (synced, _) = sync_native_xrefs(&xml).unwrap();
            let xref_checks = XREF_BM_FIELD_CHECKS.with(|c| c.get());

            TOC_CAPTION_FIELD_CHECKS.with(|c| c.set(0));
            TOC_BM_CHECKS.with(|c| c.set(0));
            let _ = sync_toc_fields_with_opts(&synced, None, &TocSyncOptions::default()).unwrap();
            let cap_checks = TOC_CAPTION_FIELD_CHECKS.with(|c| c.get());
            let bm_checks = TOC_BM_CHECKS.with(|c| c.get());
            (xref_checks, cap_checks, bm_checks)
        };

        let (xref_1k, cap_1k, bm_1k) = measure(1000);
        let (xref_2k, cap_2k, bm_2k) = measure(2000);

        let xref_ratio = xref_2k as f64 / xref_1k.max(1) as f64;
        let cap_ratio = cap_2k as f64 / cap_1k.max(1) as f64;
        let bm_ratio = bm_2k as f64 / bm_1k.max(1) as f64;

        assert!(
            xref_ratio < 2.5,
            "sync_native_xrefs bookmark checks must scale near-linearly (1k={xref_1k}, 2k={xref_2k}, ratio={xref_ratio:.2})"
        );
        assert!(
            cap_ratio < 2.5,
            "caption TOC field checks must scale near-linearly (1k={cap_1k}, 2k={cap_2k}, ratio={cap_ratio:.2})"
        );
        assert!(
            bm_ratio < 2.5,
            "TOC bookmark reuse checks must scale near-linearly (1k={bm_1k}, 2k={bm_2k}, ratio={bm_ratio:.2})"
        );
    }
}
