#![expect(
    dead_code,
    reason = "Typed parameter structs and enums are consumed by schemars::JsonSchema to derive MCP tool schemas"
)]

use std::borrow::Cow;

use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::batch::BatchOp;

// ---------------------------------------------------------------------------
// Shared reusable schema types
// ---------------------------------------------------------------------------

/// Either a single string (or comma-separated string) or an array of strings.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum StringOrArray {
    Single(String),
    List(Vec<String>),
}

impl JsonSchema for StringOrArray {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("StringOrArray")
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": ["string", "array"],
            "items": { "type": "string" }
        })
    }
}

/// Numeric value or formatted string (e.g. `12`, `"12pt"`, `"10.5pt"`).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum NumberOrString {
    Number(f64),
    String(String),
}

impl JsonSchema for NumberOrString {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("NumberOrString")
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": ["number", "string"]
        })
    }
}

/// String or integer value (e.g. section heading query or 0-based section index).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum StringOrInt {
    String(String),
    Int(i64),
}

impl JsonSchema for StringOrInt {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("StringOrInt")
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": ["string", "integer"]
        })
    }
}

/// Length or margin value specified as non-negative integer twips or a unit string (e.g. `1440`, `"1in"`, `"2.54cm"`, `"12pt"`).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum LengthMargin {
    Twips(u32),
    Length(String),
}

impl JsonSchema for LengthMargin {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("LengthMargin")
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": ["integer", "string"],
            "minimum": 0
        })
    }
}

/// Boolean or string value (e.g. `true`, `false`, `"clear"`).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum BoolOrString {
    Bool(bool),
    String(String),
}

impl JsonSchema for BoolOrString {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("BoolOrString")
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": ["boolean", "string"]
        })
    }
}

/// OOXML relationship ID string (e.g. `"rId5"`).
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct RelationshipId(pub String);

/// Arbitrary JSON object map.
#[derive(Debug, Deserialize)]
pub struct JsonObject(pub Map<String, Value>);

impl JsonSchema for JsonObject {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("JsonObject")
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object"
        })
    }
}

/// Array of non-negative 0-based indices or a range string (e.g. `"0-2"`, `"0,2-4"`).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum UsizeListOrRange {
    List(Vec<usize>),
    Range(String),
}

impl JsonSchema for UsizeListOrRange {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("UsizeListOrRange")
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "anyOf": [
                {
                    "type": "array",
                    "items": { "type": "integer", "minimum": 0 }
                },
                { "type": "string" }
            ]
        })
    }
}

/// Column widths as an array of positive numbers/integers or a comma-separated string.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum WidthsInput {
    List(Vec<f64>),
    Csv(String),
}

impl JsonSchema for WidthsInput {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("WidthsInput")
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "anyOf": [
                {
                    "type": "array",
                    "items": { "type": "number" }
                },
                { "type": "string" }
            ]
        })
    }
}

/// Revision ID array accepting either strings or integers.
#[derive(Debug, Deserialize)]
pub struct StringOrIntArray(pub Vec<StringOrInt>);

impl JsonSchema for StringOrIntArray {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("StringOrIntArray")
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "array",
            "items": { "type": ["string", "integer"] }
        })
    }
}

/// Chart numeric series values as a comma-separated string or a non-empty array of finite numbers (or numeric strings).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum ChartValues {
    Csv(String),
    Array(Vec<NumberOrString>),
}

impl JsonSchema for ChartValues {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("ChartValues")
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "anyOf": [
                { "type": "string" },
                {
                    "type": "array",
                    "minItems": 1,
                    "items": { "type": ["number", "string"] }
                }
            ]
        })
    }
}

/// Chart category labels as a comma-separated string or a non-empty array of strings/numbers.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum ChartCategories {
    Csv(String),
    Array(Vec<NumberOrString>),
}

impl JsonSchema for ChartCategories {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("ChartCategories")
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "anyOf": [
                { "type": "string" },
                {
                    "type": "array",
                    "minItems": 1,
                    "items": { "type": ["string", "number"] }
                }
            ]
        })
    }
}

/// Inline CSL-JSON item payload accepted as a JSON string, single object, or array of objects.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum ItemsJsonInput {
    Array(Vec<JsonObject>),
    Object(JsonObject),
    String(String),
}

impl JsonSchema for ItemsJsonInput {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("ItemsJsonInput")
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "anyOf": [
                {
                    "type": "array",
                    "items": { "type": "object" }
                },
                { "type": "object" },
                { "type": "string" }
            ]
        })
    }
}

// ---------------------------------------------------------------------------
// Shared flattened parameter groups
// ---------------------------------------------------------------------------

/// Common output path and mutation guard parameters shared by mutating tools.
#[derive(Debug, Deserialize, JsonSchema)]
struct MutationCommonParams {
    /// Destination `.docx` path (defaults to modifying `file` in place when omitted).
    #[serde(default)]
    output: Option<String>,
    /// Allow overwriting an existing output path (default true; blocked under `--no-overwrite`).
    #[serde(default)]
    overwrite: Option<bool>,
    /// Refresh Microsoft Word on macOS if the target file is currently open.
    #[serde(default)]
    word_sync: Option<bool>,
    /// Expected input file SHA-256 hex digest for optimistic concurrency control.
    #[serde(default)]
    if_match: Option<String>,
    /// Validate and preview changes without writing to disk.
    #[serde(default)]
    dry_run: Option<bool>,
}

/// Write guard parameters for tools whose `output` field is required or has custom semantics.
#[derive(Debug, Deserialize, JsonSchema)]
struct WriteGuardParams {
    /// Allow overwriting an existing output path (default true; blocked under `--no-overwrite`).
    #[serde(default)]
    overwrite: Option<bool>,
    /// Refresh Microsoft Word on macOS if the target file is currently open.
    #[serde(default)]
    word_sync: Option<bool>,
    /// Expected input file SHA-256 hex digest for optimistic concurrency control.
    #[serde(default)]
    if_match: Option<String>,
    /// Validate and preview changes without writing to disk.
    #[serde(default)]
    dry_run: Option<bool>,
}

/// Paragraph scoping filters shared across read, search, lint, review, and formatting tools.
#[derive(Debug, Deserialize, JsonSchema)]
struct ScopeFilterParams {
    /// Optional paragraph selector or array of selectors (`p10`, `p10,p14`, `p20-p22`, `p20..p22`, `id:<paraId>`, `bm:<name>`).
    #[serde(default)]
    para: Option<StringOrArray>,
    /// Optional paragraph index range (e.g. `p0..p40` or `p0-p40`).
    #[serde(default)]
    range: Option<String>,
    /// Optional heading query to scope results to a specific section.
    #[serde(default)]
    section: Option<String>,
    /// Optional paragraph style filter (case-insensitive substring).
    #[serde(default)]
    style: Option<String>,
    /// Optional paragraph text filter (case-sensitive substring).
    #[serde(default)]
    contains: Option<String>,
    /// Restrict scope to main body paragraphs (excluding tables and non-body regions).
    #[serde(default)]
    body_only: Option<bool>,
    /// Restrict scope to heading paragraphs only.
    #[serde(default)]
    headings_only: Option<bool>,
    /// Restrict scope to paragraphs inside tables only.
    #[serde(default)]
    tables_only: Option<bool>,
}

/// Cursor and byte-budget pagination controls.
#[derive(Debug, Deserialize, JsonSchema)]
struct PaginationParams {
    /// Maximum number of items to return in one page.
    #[serde(default)]
    #[schemars(range(min = 1))]
    limit: Option<u64>,
    /// 0-based item offset for pagination.
    #[serde(default)]
    offset: Option<u64>,
    /// Opaque pagination cursor returned by a previous call (alias for `offset`).
    #[serde(default)]
    cursor: Option<String>,
    /// Approximate UTF-8 byte budget for truncating large JSON responses (minimum 256).
    #[serde(default)]
    #[schemars(range(min = 256))]
    max_bytes: Option<u64>,
}

/// Track Changes toggle and author attribution parameters.
#[derive(Debug, Deserialize, JsonSchema)]
struct TrackAuthorParams {
    /// Record edits as OOXML Track Changes (`<w:ins>`/`<w:del>`) instead of direct overwrites.
    #[serde(default)]
    track: Option<bool>,
    /// Author name recorded on Track Changes revisions or comments.
    #[serde(default)]
    author: Option<String>,
}

/// Zotero SQLite and external bibliography source parameters.
#[derive(Debug, Deserialize, JsonSchema)]
struct ZoteroSourceParams {
    /// Path to local Zotero SQLite database (`zotero.sqlite`).
    #[serde(default)]
    db: Option<String>,
    /// Path to an external `.bib`, `.ris`, or CSL-JSON bibliography file.
    #[serde(default)]
    bib: Option<String>,
    /// Zotero library name or numeric ID to filter items.
    #[serde(default)]
    library: Option<String>,
    /// Zotero group library name or numeric ID to filter items.
    #[serde(default)]
    group: Option<String>,
}

/// Shared margin parameters accepting integer twips or unit length strings (e.g. `1440`, `"1in"`, `"2.54cm"`).
#[derive(Debug, Deserialize, JsonSchema)]
struct MarginParams {
    /// Uniform margin on all four sides in twips or a length string (e.g. `1440`, `"1in"`, `"2.54cm"`).
    #[serde(default)]
    margin: Option<LengthMargin>,
    /// Top margin in twips or a length string (e.g. `1440`, `"1in"`, `"2.54cm"`).
    #[serde(default)]
    margin_top: Option<LengthMargin>,
    /// Bottom margin in twips or a length string (e.g. `1440`, `"1in"`, `"2.54cm"`).
    #[serde(default)]
    margin_bottom: Option<LengthMargin>,
    /// Left margin in twips or a length string (e.g. `1440`, `"1in"`, `"2.54cm"`).
    #[serde(default)]
    margin_left: Option<LengthMargin>,
    /// Right margin in twips or a length string (e.g. `1440`, `"1in"`, `"2.54cm"`).
    #[serde(default)]
    margin_right: Option<LengthMargin>,
}

// ---------------------------------------------------------------------------
// Shared action & mode enums
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
enum NewPreset {
    Blank,
    AcademicEn,
    AcademicZh,
    Nature,
    CoverLetter,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum PaperSize {
    A4,
    Letter,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum StatsView {
    Final,
    Original,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum ReadViewMode {
    Final,
    Original,
    Markup,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum TextboxMode {
    List,
    Read,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum LintProfile {
    General,
    Academic,
    Nature,
    Submission,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum CommentsListAction {
    List,
    Export,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum CommentsExportFormat {
    Md,
    Csv,
    Json,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum TableReadFormat {
    Csv,
    Tsv,
    Md,
    Json,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum CiteExportFormat {
    Bib,
    Ris,
    Json,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum FormatInspectAction {
    Inspect,
    Sections,
    Styles,
    Fonts,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum MathRenderAction {
    Render,
    InsertNumbered,
    List,
    Replace,
    Delete,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum EqLayout {
    Tabs,
    Table,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum TemplateAction {
    Inspect,
    Fill,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum InsertParaAction {
    Insert,
    SplitPara,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum InsertPosition {
    After,
    Before,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum TableEditAction {
    SetCell,
    AppendRow,
    InsertRow,
    DeleteRow,
    ConvertToText,
    Merge,
    Split,
    Widths,
    Props,
    Style,
    SetFormula,
    FromCsv,
    Sync,
    Reorder,
    Link,
    Checkbox,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum VerticalAlign {
    Top,
    Center,
    Bottom,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum HorizontalAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum HeaderFooterAlign {
    Left,
    Center,
    Right,
    Both,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum XrefScope {
    Main,
    ExtendedData,
    Supplementary,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum NumberingKind {
    Auto,
    Flat,
    Chapter,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum CitePart {
    Body,
    Footnotes,
    Endnotes,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum CiteInjectMode {
    Live,
    Placeholder,
    Endnote,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum CiteUnlinkKinds {
    All,
    Zotero,
    Endnote,
    Mendeley,
    Noteexpress,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum FigureEditAction {
    Replace,
    Insert,
    Renumber,
    Sync,
    Reorder,
    Link,
    Props,
    FixOverflow,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
enum FigureWrap {
    Inline,
    TopBottom,
    Square,
    Tight,
    Through,
    Behind,
    InFront,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum XrefSyncAction {
    List,
    Sync,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum FormatApplyAction {
    Text,
    Para,
    Page,
    Compat,
    Preset,
    PageBreak,
    Break,
    Landscape,
    PageNum,
    StyleSet,
    Clear,
    Toc,
    TocStyles,
    BibStyle,
    HardenBibStyle,
    CleanOutline,
    CleanUnusedFonts,
    ReplaceFont,
    Math,
    Watermark,
    PageBorder,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum PageBorderOffsetFrom {
    Page,
    Text,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum ReviewAcceptAllAction {
    Accept,
    Reject,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum EqXrefAction {
    Sync,
    Link,
    InsertNumbered,
    SyncFields,
    SyncFrontmatter,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum ReviewSummaryFormat {
    Md,
    Json,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ReviewAcceptAction {
    Accept,
    ExportClean,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum MergeAction {
    Merge,
    Split,
    MergeFeedback,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum SplitByMode {
    Heading1,
    Heading2,
    Section,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum MergeBreakKind {
    Page,
    Section,
    None,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum FootnoteAction {
    List,
    Add,
    Delete,
    Convert,
    Props,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum NoteKindArg {
    Footnote,
    Endnote,
}

#[derive(Debug, Deserialize, JsonSchema)]
enum FootnoteRestartMode {
    #[serde(rename = "continuous")]
    Continuous,
    #[serde(rename = "each-sect")]
    EachSectKebab,
    #[serde(rename = "each-page")]
    EachPageKebab,
    #[serde(rename = "eachSect")]
    EachSectCamel,
    #[serde(rename = "eachPage")]
    EachPageCamel,
}

#[derive(Debug, Deserialize, JsonSchema)]
enum FootnoteNumFmt {
    #[serde(rename = "decimal")]
    Decimal,
    #[serde(rename = "lowerRoman")]
    LowerRoman,
    #[serde(rename = "upperRoman")]
    UpperRoman,
    #[serde(rename = "lowerLetter")]
    LowerLetter,
    #[serde(rename = "upperLetter")]
    UpperLetter,
    #[serde(rename = "chicago")]
    Chicago,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum LinkAction {
    List,
    Add,
    Update,
    Check,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum ExportAction {
    Pdf,
    Pages,
    Md,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum CiteEditAction {
    Edit,
    Remove,
    Merge,
    Repair,
    Relink,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
enum CiteStyleMode {
    Nature,
    AuthorYear,
    #[serde(rename = "gbt7714-numeric")]
    Gbt7714Numeric,
    #[serde(rename = "gbt7714-author-year")]
    Gbt7714AuthorYear,
    Ieee,
    Apa7,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum CiteSyncPreviewAction {
    Sync,
    SyncItemdata,
    SwitchStyle,
    PrefsGet,
    PrefsSet,
    Repair,
    UpgradeTemp,
    Relink,
    UnformatEndnote,
    StylesList,
    StylesSearch,
    StylesInfo,
    StylesInstall,
    StylesFetch,
    StylesRemove,
    Import,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum AuthorCase {
    Upper,
    Title,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum ListAction {
    Ls,
    Add,
    Restart,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum ListKind {
    Bullet,
    Decimal,
    Outline,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum HeaderFooterAction {
    List,
    Set,
    Unlink,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum HeaderFooterSlotArg {
    Header,
    Footer,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum HeaderFooterKind {
    Default,
    First,
    Even,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum SdtAction {
    List,
    Get,
    Set,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum BookmarkAction {
    List,
    Add,
    Delete,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum InspectAction {
    Inspect,
    ListDocuments,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum MetaAction {
    Get,
    Set,
    StyleImport,
    ProtectGet,
    ProtectSet,
    ProtectClear,
    RestoreBackup,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
enum ProtectMode {
    ReadOnly,
    Comments,
    TrackedChanges,
    Forms,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ChartAction {
    List,
    Inspect,
    UpdateData,
}

// ---------------------------------------------------------------------------
// 50 typed MCP tool parameter structs
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxNewParams {
    /// Destination path for the newly created `.docx` file.
    file: String,
    /// Built-in OOXML document preset (defaults to `blank`).
    #[serde(default)]
    preset: Option<NewPreset>,
    /// Path to a macro-free `.dotx` Word template (can be combined with `from_md` or `md`).
    #[serde(default)]
    from_dotx: Option<String>,
    /// Path to a Markdown file (with optional YAML frontmatter) to populate into the new `.docx` (can be combined with `from_dotx`).
    #[serde(default)]
    from_md: Option<String>,
    /// Inline Markdown content (with optional YAML frontmatter) to populate into the new `.docx` (can be combined with `from_dotx`).
    #[serde(default)]
    md: Option<String>,
    /// Optional base directory for resolving relative local Markdown image paths (checked against MCP sandbox).
    #[serde(default)]
    resource_dir: Option<String>,
    /// Strip template sample body paragraphs while preserving `sectPr`/styles/headers (when combined with `from_md`/`md`, replaces the template body cleanly without a trailing blank paragraph).
    #[serde(default)]
    clear_body: Option<bool>,
    /// Document title written to `docProps/core.xml`.
    #[serde(default)]
    title: Option<String>,
    /// Document author written to `docProps/core.xml`.
    #[serde(default)]
    author: Option<String>,
    /// Default page paper size (`a4` or `letter`).
    #[serde(default)]
    paper: Option<PaperSize>,
    /// Overwrite an existing file at `file` when true.
    #[serde(default)]
    force: Option<bool>,
    #[serde(flatten)]
    guard: WriteGuardParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxInspectParams {
    /// Action to perform (default: 'inspect'); use 'list_documents' to list available .docx files in allowed sandbox read roots.
    #[serde(default)]
    action: Option<InspectAction>,
    /// Path to .docx file (required when action is 'inspect').
    #[serde(default)]
    file: Option<String>,
    /// Use streaming scanner without full `DocumentIndex` construction or citation validation.
    #[serde(default)]
    fast: Option<bool>,
    /// Optional directory inside allowed read roots to scan when action is 'list_documents' (defaults to all allowed read roots).
    #[serde(default)]
    directory: Option<String>,
    /// Scan subdirectories recursively when action is 'list_documents' (default: false).
    #[serde(default)]
    recursive: Option<bool>,
    /// Maximum number of documents to return when action is 'list_documents' (default: 200, max: 1000).
    #[serde(default)]
    #[schemars(range(min = 1, max = 1000))]
    limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxOutlineParams {
    /// Path to the `.docx` file to inspect.
    file: String,
    /// Optional OOXML part (`body`, `header1`, `footer1`, `footnotes`, `endnotes`, or `word/...`).
    #[serde(default)]
    part: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxStatsParams {
    /// Path to the `.docx` file to analyze.
    file: String,
    /// Track Changes text view to count (`final` accepts insertions, `original` keeps deletions).
    #[serde(default)]
    view: Option<StatsView>,
    /// Include per-section word and paragraph breakdowns.
    #[serde(default)]
    by_section: Option<bool>,
    /// Exclude table cell text from word counts.
    #[serde(default)]
    exclude_tables: Option<bool>,
    /// Include footnote and endnote text in word counts.
    #[serde(default)]
    include_footnotes: Option<bool>,
    /// Optional heading query to scope word and structure counts to a single section.
    #[serde(default)]
    section: Option<String>,
    /// Exclude References/Bibliography, Acknowledgements, Supplementary, Figure/Table captions, and Appendices.
    #[serde(default)]
    body_only: Option<bool>,
    /// Exclude References/Bibliography sections from counts.
    #[serde(default)]
    exclude_refs: Option<bool>,
    /// Exclude figure and table caption paragraphs from counts.
    #[serde(default)]
    exclude_captions: Option<bool>,
    /// Comma-separated section heading names or array of section headings to exclude.
    #[serde(default)]
    exclude_sections: Option<StringOrArray>,
    /// Synchronize computed word/character/paragraph counts into `docProps/app.xml`.
    #[serde(default)]
    sync_app_xml: Option<bool>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxReadParams {
    /// Path to the `.docx` file to read.
    file: String,
    #[serde(flatten)]
    scope: ScopeFilterParams,
    /// Optional OOXML part (`body`, `all`, `header1`, `footer1`, `footnotes`, `endnotes`, `comments`, or `word/...`).
    #[serde(default)]
    part: Option<String>,
    /// Revision rendering view (`final`, `original`, or `markup`).
    #[serde(default)]
    view: Option<ReadViewMode>,
    /// Collapse table rows into compact pipe-delimited single items.
    #[serde(default)]
    inline_tables: Option<bool>,
    /// Attach referenced footnote and endnote snippets to matching paragraphs.
    #[serde(default)]
    include_notes: Option<bool>,
    /// Attach anchored reviewer comment snippets to matching paragraphs.
    #[serde(default)]
    include_comments: Option<bool>,
    /// Optional textbox inspection mode (`list` all textboxes or `read` one selected textbox).
    #[serde(default)]
    textbox: Option<TextboxMode>,
    /// 0-based textbox index when `textbox="read"`.
    #[serde(default)]
    textbox_idx: Option<u64>,
    /// DrawingML `wp:docPr/@id` selector when `textbox="read"`.
    #[serde(default)]
    textbox_id: Option<String>,
    /// DrawingML `wp:docPr/@name` selector when `textbox="read"`.
    #[serde(default)]
    textbox_name: Option<String>,
    /// Visible-text anchor substring selector when `textbox="read"`.
    #[serde(default)]
    textbox_anchor: Option<String>,
    /// Inspect `{{key}}` template placeholders instead of returning paragraphs.
    #[serde(default)]
    template_inspect: Option<bool>,
    /// Include paragraphs inside `<w:sdt>` Content Controls.
    #[serde(default)]
    include_sdt: Option<bool>,
    #[serde(flatten)]
    page: PaginationParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxSearchParams {
    /// Path to the `.docx` file to search.
    file: String,
    /// Literal substring or regular expression pattern to search for.
    pattern: String,
    /// Optional OOXML part (`body`, `all`, `header1`, `footer1`, `footnotes`, `endnotes`, `comments`, or `word/...`).
    #[serde(default)]
    part: Option<String>,
    #[serde(flatten)]
    scope: ScopeFilterParams,
    /// Interpret `pattern` as a regular expression when true.
    #[serde(default)]
    regex: Option<bool>,
    /// Revision rendering view (`final`, `original`, or `markup`).
    #[serde(default)]
    view: Option<ReadViewMode>,
    #[serde(flatten)]
    page: PaginationParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxValidateParams {
    /// Path to the `.docx` file to validate.
    file: String,
    /// Escalate warnings (such as unused media or minor hygiene notices) to validation failures.
    #[serde(default)]
    strict: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxLintParams {
    /// Path to the `.docx` file to lint.
    file: String,
    /// Linting rule profile (`general`, `academic`, `nature`, or `submission`).
    #[serde(default)]
    profile: Option<LintProfile>,
    #[serde(flatten)]
    scope: ScopeFilterParams,
    /// Include document-level structural issues alongside paragraph-scoped issues.
    #[serde(default)]
    include_doc_issues: Option<bool>,
    #[serde(flatten)]
    page: PaginationParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCommentsListParams {
    /// Path to the `.docx` file to read comments from.
    file: String,
    /// Operation mode (`list` returns comment entries; `export` produces a Response-to-Reviewers report).
    #[serde(default)]
    action: Option<CommentsListAction>,
    /// Output format for `action="export"` (`md`, `csv`, or `json`).
    #[serde(default)]
    format: Option<CommentsExportFormat>,
    /// Include resolved comments in the output.
    #[serde(default)]
    include_resolved: Option<bool>,
    /// Filter comments by author name.
    #[serde(default)]
    author: Option<String>,
    /// Return only unresolved comments when true.
    #[serde(default)]
    unresolved_only: Option<bool>,
    #[serde(flatten)]
    page: PaginationParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxTableReadParams {
    /// Path to the `.docx` file containing tables.
    file: String,
    /// 0-based table index to read or export (omit to list all tables).
    #[serde(default)]
    table: Option<u64>,
    /// Export format for the selected table (`csv`, `tsv`, `md`, or `json`).
    #[serde(default)]
    format: Option<TableReadFormat>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCiteListParams {
    /// Optional path to a `.docx` file to inspect or export embedded citation fields from.
    #[serde(default)]
    file: Option<String>,
    /// Export embedded Zotero/EndNote references in `bib`, `ris`, or `json` format.
    #[serde(default)]
    export: Option<CiteExportFormat>,
    #[serde(flatten)]
    zotero: ZoteroSourceParams,
    /// List available personal and group Zotero libraries instead of items.
    #[serde(default)]
    list_libraries: Option<bool>,
    /// Filter Zotero library items by collection name or path.
    #[serde(default)]
    collection: Option<String>,
    /// Include items in child sub-collections when filtering by `collection`.
    #[serde(default)]
    recursive: Option<bool>,
    /// Filter by tag name or array of tag names.
    #[serde(default)]
    tag: Option<StringOrArray>,
    /// Filter by Zotero itemType name or array of itemType names.
    #[serde(default, rename = "type")]
    r#type: Option<StringOrArray>,
    #[serde(flatten)]
    page: PaginationParams,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCiteDbInfoParams {
    /// Optional explicit path to local Zotero SQLite database (`zotero.sqlite`).
    #[serde(default)]
    db: Option<String>,
    /// Include personal and group library details when true.
    #[serde(default)]
    list_libraries: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCiteSearchParams {
    /// Search query matching title, author, year, DOI, PMID, PMCID, arXiv ID, or citation key.
    #[serde(default)]
    query: Option<String>,
    /// Maximum number of search matches to return.
    #[serde(default)]
    #[schemars(range(min = 1))]
    limit: Option<u64>,
    #[serde(flatten)]
    zotero: ZoteroSourceParams,
    /// Query a running Better BibTeX JSON-RPC endpoint instead of SQLite.
    #[serde(default)]
    bbt: Option<bool>,
    /// Custom Better BibTeX JSON-RPC URL (default `http://127.0.0.1:23119/better-bibtex/json-rpc`).
    #[serde(default)]
    bbt_url: Option<String>,
    /// List available personal and group Zotero libraries instead of searching items.
    #[serde(default)]
    list_libraries: Option<bool>,
    /// Filter Zotero search results to a specific collection name or path.
    #[serde(default)]
    collection: Option<String>,
    /// Include sub-collections when filtering by `collection`.
    #[serde(default)]
    recursive: Option<bool>,
    /// Filter by Zotero tag name or array of tag names.
    #[serde(default)]
    tag: Option<StringOrArray>,
    /// Filter by Zotero itemType name or array of itemType names.
    #[serde(default, rename = "type")]
    r#type: Option<StringOrArray>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCiteAuditParams {
    /// Path to the `.docx` file to audit.
    file: String,
    #[serde(flatten)]
    zotero: ZoteroSourceParams,
    /// Optional Zotero collection filter for cross-checking uncited or stale references.
    #[serde(default)]
    collection: Option<String>,
    /// Check embedded Zotero item URIs against the live local Zotero SQLite database for drift.
    #[serde(default)]
    check_db_uri_drift: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxFigureListParams {
    /// Path to the `.docx` file to inspect.
    file: String,
    /// Run print-readiness audit checking DPI, alpha transparency, aspect ratio, and source-file staleness.
    #[serde(default)]
    audit: Option<bool>,
    /// Directory containing original source figure files for SHA-256 staleness comparison (when `audit=true`).
    #[serde(default)]
    source_dir: Option<String>,
    /// Minimum acceptable print DPI threshold for `audit=true` (default 300).
    #[serde(default)]
    min_dpi: Option<f64>,
    /// Flag images containing alpha transparency channels when `audit=true`.
    #[serde(default)]
    require_opaque: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxFormatInspectParams {
    /// Path to the `.docx` file to inspect.
    file: String,
    /// Inspection mode (`inspect` layout/typography, `sections` breaks, `styles` catalog, or `fonts` embedded fontTable).
    #[serde(default)]
    action: Option<FormatInspectAction>,
    #[serde(flatten)]
    scope: ScopeFilterParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxMathRenderParams {
    /// Operation mode (`render` LaTeX to OMML, `insert_numbered`, `list`, `replace`, or `delete` equations).
    #[serde(default)]
    action: Option<MathRenderAction>,
    /// LaTeX-subset mathematical expression to compile into OMML.
    #[serde(default)]
    latex: Option<String>,
    /// Replacement LaTeX expression for `action="replace"`.
    #[serde(default)]
    new_latex: Option<String>,
    /// Render as block display math (`<m:oMathPara>`) when true.
    #[serde(default)]
    display: Option<bool>,
    /// Render as inline math (`<m:oMath>`) when true.
    #[serde(default)]
    inline: Option<bool>,
    /// Insert as a right-numbered display equation when `file` is supplied.
    #[serde(default)]
    numbered: Option<bool>,
    /// Target `.docx` file path for `insert_numbered`, `list`, `replace`, or `delete`.
    #[serde(default)]
    file: Option<String>,
    /// Optional OOXML part selector (`body`, `header1`, `footnotes`, etc.).
    #[serde(default)]
    part: Option<String>,
    /// 0-based equation index for `action="replace"` or `action="delete"`.
    #[serde(default)]
    index: Option<u64>,
    #[serde(flatten)]
    scope: ScopeFilterParams,
    /// 1-based occurrence index when multiple equations match a paragraph or `find` query.
    #[serde(default)]
    #[schemars(range(min = 1))]
    nth: Option<u64>,
    /// Substring query to locate an existing equation for `action="replace"` or `action="delete"`.
    #[serde(default)]
    find: Option<String>,
    /// Paragraph selector after which to insert a numbered display equation.
    #[serde(default)]
    after: Option<String>,
    /// Paragraph selector before which to insert a numbered display equation.
    #[serde(default)]
    before: Option<String>,
    /// Optional bookmark/cross-reference label for a newly inserted numbered equation.
    #[serde(default)]
    label: Option<String>,
    /// Numbered equation layout strategy (`tabs` or `table`).
    #[serde(default)]
    layout: Option<EqLayout>,
    /// Emit native Word `SEQ Equation` field numbering instead of static numbers.
    #[serde(default)]
    seq: Option<bool>,
    #[serde(flatten)]
    track: TrackAuthorParams,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxEditReplaceTextParams {
    /// Path to the `.docx` file to edit.
    file: String,
    /// Optional OOXML part selector (`body`, `header1`, `footer1`, `footnotes`, `endnotes`, or `word/...`).
    #[serde(default)]
    part: Option<String>,
    /// Target paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
    #[serde(default)]
    para: Option<String>,
    /// Unique visible-text anchor substring identifying the target paragraph.
    #[serde(default)]
    anchor: Option<String>,
    /// 0-based textbox index to target text inside a DrawingML textbox.
    #[serde(default)]
    textbox_idx: Option<u64>,
    /// DrawingML `wp:docPr/@id` selector for targeting a textbox.
    #[serde(default)]
    textbox_id: Option<String>,
    /// DrawingML `wp:docPr/@name` selector for targeting a textbox.
    #[serde(default)]
    textbox_name: Option<String>,
    /// Visible-text anchor substring selector for targeting a textbox.
    #[serde(default)]
    textbox_anchor: Option<String>,
    /// Substring to replace (may span `<m:oMath>` or citation fields using `{{MATH}}`/`{{FIELD}}`/`{{BARRIER}}`).
    #[serde(default)]
    old: Option<String>,
    /// Replacement text (supports WordX inline markup unless `plain=true`).
    #[serde(default)]
    new: Option<String>,
    /// Replace all occurrences in the target paragraph instead of requiring a single match.
    #[serde(default)]
    all: Option<bool>,
    /// Treat `new` as literal plain text without parsing inline markup.
    #[serde(default)]
    plain: Option<bool>,
    /// Emit word-level Track Changes diffs when `track=true` (default true).
    #[serde(default)]
    word_diff: Option<bool>,
    /// Allow replacing text inside `<w:sdt>` Content Controls.
    #[serde(default)]
    include_sdt: Option<bool>,
    /// Preserve matching inline `<w:vertAlign>` superscript/subscript spans when replacing text (especially with `plain=true`).
    #[serde(default)]
    preserve_vert_align: Option<bool>,
    /// Template placeholder mode (`inspect` lists `{{key}}` placeholders; `fill` substitutes `template_data`).
    #[serde(default)]
    template_action: Option<TemplateAction>,
    /// JSON object mapping template placeholder keys to replacement values for `template_action="fill"`.
    #[serde(default)]
    template_data: Option<JsonObject>,
    /// Path to a JSON file containing placeholder values for `template_action="fill"`.
    #[serde(default)]
    template_data_file: Option<String>,
    /// Fail `template_action="fill"` if any `{{key}}` placeholder is missing from `template_data`.
    #[serde(default)]
    strict: Option<bool>,
    /// Parse WordX inline markup inside `template_data` string values.
    #[serde(default)]
    rich: Option<bool>,
    #[serde(flatten)]
    track: TrackAuthorParams,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxEditInsertParagraphParams {
    /// Path to the `.docx` file to edit.
    file: String,
    /// Operation mode (`insert` adds a paragraph or Markdown blocks; `split_para` splits an existing paragraph).
    #[serde(default)]
    action: Option<InsertParaAction>,
    /// Optional OOXML part selector (`body`, `header1`, `footer1`, `footnotes`, `endnotes`, or `word/...`).
    #[serde(default)]
    part: Option<String>,
    /// Target anchor paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
    #[serde(default)]
    para: Option<String>,
    /// Unique visible-text anchor substring identifying the reference paragraph.
    #[serde(default)]
    anchor: Option<String>,
    /// Substring or paragraph selector after which to insert (or split point for `action="split_para"`).
    #[serde(default)]
    after: Option<String>,
    /// Substring or paragraph selector before which to split (`action="split_para"`).
    #[serde(default)]
    before: Option<String>,
    /// 0-based character offset at which to split the paragraph (`action="split_para"`).
    #[serde(default)]
    at_char: Option<u64>,
    /// 1-based match occurrence for `after`/`before` split delimiters (`action="split_para"`).
    #[serde(default)]
    #[schemars(range(min = 1))]
    occurrence: Option<u64>,
    /// New paragraph text to insert (supports inline markup unless `plain=true`).
    #[serde(default)]
    text: Option<String>,
    /// Inline Markdown content to convert and append via `PatchSet`.
    #[serde(default)]
    md: Option<String>,
    /// Path to a Markdown file to convert and append via `PatchSet`.
    #[serde(default)]
    md_file: Option<String>,
    /// Optional base directory for resolving relative local Markdown image paths (checked against MCP sandbox).
    #[serde(default)]
    resource_dir: Option<String>,
    /// Insertion position relative to the anchor paragraph (`after` or `before`; default `after`).
    #[serde(default)]
    position: Option<InsertPosition>,
    /// Treat `text` as literal plain text without inline markup parsing.
    #[serde(default)]
    plain: Option<bool>,
    /// Preserve cloned `<w:keepNext/>` and `<w:outlineLvl>` from heading anchors (default false).
    #[serde(default)]
    preserve_heading_props: Option<bool>,
    #[serde(flatten)]
    track: TrackAuthorParams,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxEditDeleteParagraphParams {
    /// Path to the `.docx` file to edit.
    file: String,
    /// Target paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
    #[serde(default)]
    para: Option<String>,
    /// Unique visible-text anchor substring identifying the paragraph to delete.
    #[serde(default)]
    anchor: Option<String>,
    /// Allow deleting a paragraph containing live Zotero/EndNote citation fields.
    #[serde(default)]
    allow_citation_delete: Option<bool>,
    #[serde(flatten)]
    track: TrackAuthorParams,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxTableEditParams {
    /// Path to the `.docx` file to edit.
    file: String,
    /// Table editing action to perform.
    action: TableEditAction,
    /// 0-based table index in document order (default 0).
    #[serde(default)]
    table: Option<i64>,
    /// 0-based row index for `set_cell`, `delete_row`, `split`, or `set_formula`.
    #[serde(default)]
    row: Option<i64>,
    /// 0-based row index before which to insert a new row (`action="insert_row"`).
    #[serde(default)]
    before_row: Option<i64>,
    /// 0-based column index for `set_cell`, `split`, or `set_formula`.
    #[serde(default)]
    col: Option<i64>,
    /// 0-based start row index for `action="merge"`.
    #[serde(default)]
    r1: Option<i64>,
    /// 0-based start column index for `action="merge"`.
    #[serde(default)]
    c1: Option<i64>,
    /// 0-based end row index (inclusive) for `action="merge"`.
    #[serde(default)]
    r2: Option<i64>,
    /// 0-based end column index (inclusive) for `action="merge"`.
    #[serde(default)]
    c2: Option<i64>,
    /// Column widths for `action="widths"` as an array of numbers or comma-separated string.
    #[serde(default)]
    widths: Option<WidthsInput>,
    /// Interpret `widths` as percentages instead of twips (`action="widths"`).
    #[serde(default)]
    percent: Option<bool>,
    /// Target 0-based row indices for `action="props"` as an integer array or range string (e.g. `"0-2"`).
    #[serde(default)]
    rows: Option<UsizeListOrRange>,
    /// Target 0-based column indices for `action="props"` as an integer array or range string (e.g. `"0,2-3"`).
    #[serde(default)]
    cols: Option<UsizeListOrRange>,
    /// Mark targeted rows as repeating header rows (`<w:tblHeader/>`) for `action="props"`.
    #[serde(default)]
    tbl_header: Option<bool>,
    /// Prevent targeted rows from splitting across page boundaries (`<w:cantSplit/>`) for `action="props"`.
    #[serde(default)]
    cant_split: Option<bool>,
    /// Enable or disable cell fit-text (`<w:tcFitText/>`) for `action="props"`.
    #[serde(default)]
    fit_text: Option<bool>,
    /// Alias for repeating header rows when importing or styling tables.
    #[serde(default)]
    repeat_header: Option<bool>,
    /// Hex RGB cell fill shading color (e.g. `"F2F2F2"`) for `action="props"`.
    #[serde(default)]
    shading: Option<String>,
    /// Vertical cell alignment (`top`, `center`, `bottom`) for `action="props"`.
    #[serde(default)]
    v_align: Option<VerticalAlign>,
    /// Horizontal cell alignment (`left`, `center`, `right`) for `action="props"`.
    #[serde(default)]
    h_align: Option<HorizontalAlign>,
    /// Word table formula expression (e.g. `"SUM(ABOVE)"`) for `action="set_formula"`.
    #[serde(default)]
    expr: Option<String>,
    #[serde(flatten)]
    margins: MarginParams,
    /// Cell text content for `action="set_cell"`.
    #[serde(default)]
    text: Option<String>,
    /// Ordered cell text values for `action="append_row"` or `action="insert_row"`.
    #[serde(default)]
    cells: Option<Vec<String>>,
    /// Inline CSV/TSV table content for `action="from_csv"`.
    #[serde(default)]
    csv: Option<String>,
    /// Path to a CSV/TSV file to import for `action="from_csv"`.
    #[serde(default)]
    csv_file: Option<String>,
    /// Paragraph selector after which to insert a new table (`action="from_csv"`).
    #[serde(default)]
    after: Option<String>,
    /// Treat the first row of CSV input as a repeating header row (`action="from_csv"`).
    #[serde(default)]
    has_header: Option<bool>,
    /// Single-character CSV column delimiter override (default `,`).
    #[serde(default)]
    delimiter: Option<String>,
    /// Table style preset name (`three-line`, `apa`, `ieee`, `grid`) for `action="style"` or `action="props"`.
    #[serde(default)]
    preset: Option<String>,
    /// Table numbering scope (`main`, `extended_data`, `supplementary`) for `sync`/`reorder`/`link`.
    #[serde(default)]
    scope: Option<XrefScope>,
    /// New 1-based table order specification (e.g. `"2,1,3"`) for `action="reorder"`.
    #[serde(default)]
    order: Option<String>,
    /// Comma-separated 1-based table numbers to delete for `action="reorder"`.
    #[serde(default)]
    delete: Option<String>,
    /// Numbering style (`auto`, `flat`, `chapter`) for `sync`/`reorder`/`link`.
    #[serde(default)]
    numbering: Option<NumberingKind>,
    /// Optional chapter prefix override for chapter-based table numbering.
    #[serde(default)]
    chapter: Option<String>,
    /// Optional custom table caption label prefix for `sync`/`reorder`/`link`.
    #[serde(default)]
    custom_label: Option<String>,
    /// Companion `.docx` paths whose table cross-references should be updated alongside `file`.
    #[serde(default)]
    cross_docs: Option<Vec<String>>,
    /// Checkbox label for `action="checkbox"` or custom table label for `sync`/`reorder`/`link`.
    #[serde(default)]
    label: Option<String>,
    /// Target checked state for `action="checkbox"`.
    #[serde(default)]
    checked: Option<bool>,
    /// Parse WordX inline markup in cell text for `set_cell`/`append_row`/`insert_row`.
    #[serde(default)]
    markup: Option<bool>,
    /// Allow deleting a row containing live citation fields (`action="delete_row"`).
    #[serde(default)]
    allow_citation_delete: Option<bool>,
    #[serde(flatten)]
    track: TrackAuthorParams,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCiteInjectParams {
    /// Path to the `.docx` file to inject a citation into.
    file: String,
    /// Target document part (`body`, `footnotes`, or `endnotes`; default `body`).
    #[serde(default)]
    part: Option<CitePart>,
    /// 1-based footnote or endnote ID when `part` is `footnotes` or `endnotes`.
    #[serde(default)]
    #[schemars(range(min = 1))]
    note_id: Option<u64>,
    /// 0-based table index when injecting into a table cell.
    #[serde(default)]
    table: Option<u64>,
    /// 0-based row index when injecting into a table cell.
    #[serde(default)]
    row: Option<u64>,
    /// 0-based column index when injecting into a table cell.
    #[serde(default)]
    col: Option<u64>,
    /// Target paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
    #[serde(default)]
    para: Option<String>,
    /// Unique visible-text anchor substring identifying the target paragraph.
    #[serde(default)]
    anchor: Option<String>,
    /// Substring within the paragraph immediately after which to insert the citation.
    #[serde(default)]
    after: Option<String>,
    /// Zotero item keys, DOIs, or BibTeX citation keys to include in the citation cluster.
    #[serde(default)]
    keys: Option<Vec<String>>,
    /// Display label text for placeholder or explicit citation rendering.
    #[serde(default)]
    label: Option<String>,
    /// Explicit visible citation text override (e.g. `"[1]"`).
    #[serde(default)]
    display: Option<String>,
    /// Page/section/figure locator value for single-item citations.
    #[serde(default)]
    locator: Option<String>,
    /// CSL locator label type (e.g. `page`, `chapter`, `figure`).
    #[serde(default)]
    locator_label: Option<String>,
    /// Text prefix placed before the citation item.
    #[serde(default)]
    prefix: Option<String>,
    /// Text suffix placed after the citation item.
    #[serde(default)]
    suffix: Option<String>,
    /// Suppress author name in author-year citations.
    #[serde(default)]
    suppress_author: Option<bool>,
    /// Per-item CSL specification objects (`key`, `locator`, `label`, `prefix`, `suffix`, `suppress_author`).
    #[serde(default)]
    item_specs: Option<Vec<JsonObject>>,
    /// Citation injection mode (`live` Zotero CSL field, yellow `placeholder`, or `endnote` CWYW marker).
    #[serde(default)]
    mode: Option<CiteInjectMode>,
    #[serde(flatten)]
    zotero: ZoteroSourceParams,
    /// Query a running Better BibTeX JSON-RPC server for item resolution.
    #[serde(default)]
    bbt: Option<bool>,
    /// Custom Better BibTeX JSON-RPC URL.
    #[serde(default)]
    bbt_url: Option<String>,
    /// Citation style identifier or slug (e.g. `nature`, `apa`).
    #[serde(default)]
    style: Option<String>,
    /// Format numeric citation display text as superscript (default true).
    #[serde(default)]
    superscript: Option<bool>,
    #[serde(flatten)]
    track: TrackAuthorParams,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCiteUnlinkParams {
    /// Path to the source `.docx` file.
    file: String,
    /// Destination `.docx` path for the unlinked submission copy.
    output: String,
    /// Citation system scope to unlink (`all`, `zotero`, `endnote`, `mendeley`, `noteexpress`).
    #[serde(default)]
    kinds: Option<CiteUnlinkKinds>,
    #[serde(flatten)]
    guard: WriteGuardParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxFigureEditParams {
    /// Path to the `.docx` file to edit.
    file: String,
    /// Figure editing action to perform.
    action: FigureEditAction,
    /// 0-based figure index for `action="replace"` or `action="props"`.
    #[serde(default)]
    figure: Option<i64>,
    /// 0-based figure index alias for `action="props"`.
    #[serde(default)]
    index: Option<u64>,
    /// OOXML image relationship ID (e.g. `"rId5"`) for `action="props"` (legacy alias: `rid`).
    #[serde(default, alias = "rid")]
    r_id: Option<RelationshipId>,
    /// Path to the image file for `action="replace"` or `action="insert"`.
    #[serde(default)]
    image: Option<String>,
    /// Target anchor paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`) for `action="insert"`.
    #[serde(default)]
    para: Option<String>,
    /// Unique visible-text anchor substring identifying the reference paragraph for `action="insert"`.
    #[serde(default)]
    anchor: Option<String>,
    /// Target figure display width in centimeters.
    #[serde(default)]
    width_cm: Option<f64>,
    /// Target figure display width in points (`action="props"`).
    #[serde(default)]
    width_pt: Option<f64>,
    /// Target figure display width in inches (`action="props"`).
    #[serde(default)]
    width_in: Option<f64>,
    /// Target figure display height in centimeters.
    #[serde(default)]
    height_cm: Option<f64>,
    /// Uniform scale multiplier applied to current figure dimensions (`action="props"`).
    #[serde(default)]
    scale: Option<f64>,
    /// Permit figure width to exceed page text-column width when true (`action="props"`).
    #[serde(default)]
    allow_overflow: Option<bool>,
    /// Caption text to insert (`action="insert"`) or caption substring selector (`action="props"`).
    #[serde(default)]
    caption: Option<String>,
    /// Optional DrawingML `wp:docPr/@name` (automatically deduplicated if already present).
    #[serde(default)]
    name: Option<String>,
    /// Paragraph style ID applied to the inserted caption (`action="insert"`).
    #[serde(default)]
    caption_style: Option<String>,
    /// Latin font family applied to the inserted caption (`action="insert"`).
    #[serde(default)]
    caption_font: Option<String>,
    /// East Asian font family applied to the inserted caption (`action="insert"`).
    #[serde(default)]
    caption_font_ea: Option<String>,
    /// East Asian font family alias for the inserted caption (`action="insert"`).
    #[serde(default)]
    caption_east_asia: Option<String>,
    /// Font size for the inserted caption in points or Chinese size keyword (`action="insert"`).
    #[serde(default)]
    caption_size: Option<NumberOrString>,
    /// Apply bold formatting to the inserted caption (`action="insert"`).
    #[serde(default)]
    caption_bold: Option<bool>,
    /// Apply italic formatting to the inserted caption (`action="insert"`).
    #[serde(default)]
    caption_italic: Option<bool>,
    /// Horizontal alignment for the inserted caption (`left`, `center`, `right`).
    #[serde(default)]
    caption_align: Option<HorizontalAlign>,
    /// Set `<w:keepNext/>` on the figure paragraph so it stays on the same page as its caption.
    #[serde(default)]
    keep_with_caption: Option<bool>,
    /// Omit `<w:keepNext/>` on the figure paragraph when true.
    #[serde(default)]
    no_keep_with_caption: Option<bool>,
    /// DrawingML alt-text description (`wp:docPr/@descr`).
    #[serde(default)]
    descr: Option<String>,
    /// DrawingML figure title attribute (`wp:docPr/@title`).
    #[serde(default)]
    title: Option<String>,
    /// Text wrapping mode for `action="props"`.
    #[serde(default)]
    wrap: Option<FigureWrap>,
    /// Horizontal figure alignment (`left`, `center`, `right`) for `action="props"`.
    #[serde(default)]
    align: Option<HorizontalAlign>,
    /// Horizontal alignment alias (`left`, `center`, `right`) for `action="props"`.
    #[serde(default)]
    h_align: Option<HorizontalAlign>,
    /// Starting 1-based figure number for `action="renumber"`.
    #[serde(default)]
    from: Option<i64>,
    /// Signed integer offset added to figure numbers `>= from` for `action="renumber"`.
    #[serde(default)]
    delta: Option<i64>,
    /// Explicit old-to-new figure renumbering map (e.g. `"3->2,4->3"`) for `action="renumber"`.
    #[serde(default)]
    map: Option<String>,
    /// Figure numbering scope (`main`, `extended_data`, `supplementary`) for `sync`/`reorder`/`link`.
    #[serde(default)]
    scope: Option<XrefScope>,
    /// New 1-based figure order specification (e.g. `"2,1,3"`) for `action="reorder"`.
    #[serde(default)]
    order: Option<String>,
    /// Comma-separated 1-based figure numbers to delete for `action="reorder"`.
    #[serde(default)]
    delete: Option<String>,
    /// Numbering style (`auto`, `flat`, `chapter`) for `sync`/`reorder`/`link`.
    #[serde(default)]
    numbering: Option<NumberingKind>,
    /// Optional chapter prefix override for chapter-based figure numbering.
    #[serde(default)]
    chapter: Option<String>,
    /// Optional custom figure caption label prefix (e.g. `"Extended Data Fig."`).
    #[serde(default)]
    label: Option<String>,
    /// Companion `.docx` paths whose figure cross-references should be updated alongside `file`.
    #[serde(default)]
    cross_docs: Option<Vec<String>>,
    #[serde(flatten)]
    track: TrackAuthorParams,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCommentsAddParams {
    /// Path to the `.docx` file to annotate.
    file: String,
    /// Target start paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
    #[serde(default)]
    para: Option<String>,
    /// Optional inclusive end paragraph selector for multi-paragraph comment ranges.
    #[serde(default)]
    end_para: Option<String>,
    /// Unique visible-text anchor substring identifying the target paragraph.
    #[serde(default)]
    anchor: Option<String>,
    /// Optional substring within the paragraph to highlight as the comment anchor span.
    #[serde(default)]
    target_text: Option<String>,
    /// Body text of the reviewer comment.
    text: String,
    /// Author name recorded on the comment.
    #[serde(default)]
    author: Option<String>,
    /// Author initials recorded on the comment.
    #[serde(default)]
    initials: Option<String>,
    /// Parent comment ID to attach this comment as a threaded reply.
    #[serde(default)]
    reply_to: Option<String>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxXrefSyncParams {
    /// Path to the `.docx` file.
    file: String,
    /// Operation mode (`list` inspects native SEQ/REF fields; `sync` updates cached field display text).
    #[serde(default)]
    action: Option<XrefSyncAction>,
    /// Set `<w:updateFields w:val="true"/>` in `word/settings.xml` so Word refreshes fields on open.
    #[serde(default)]
    update_fields_on_open: Option<bool>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxFormatApplyParams {
    /// Path to the `.docx` file to format.
    file: String,
    /// Formatting operation to perform (legacy alias: `target`).
    #[serde(alias = "target")]
    action: FormatApplyAction,
    /// Apply formatting to all body paragraphs (`action="text"` or `action="para"`).
    #[serde(default)]
    all: Option<bool>,
    /// Include table paragraphs when `all=true`.
    #[serde(default)]
    include_tables: Option<bool>,
    /// Optional paragraph index range (e.g. `p0..p20`).
    #[serde(default)]
    range: Option<String>,
    /// Optional paragraph selector or array of selectors (`p10`, `p10,p14`, `id:<paraId>`, `bm:<name>`).
    #[serde(default)]
    para: Option<StringOrArray>,
    /// Optional paragraph style filter (case-insensitive substring).
    #[serde(default)]
    style: Option<String>,
    /// Optional paragraph text filter (case-sensitive substring).
    #[serde(default)]
    contains: Option<String>,
    /// Restrict scope to main body paragraphs only.
    #[serde(default)]
    body_only: Option<bool>,
    /// Restrict scope to heading paragraphs only.
    #[serde(default)]
    headings_only: Option<bool>,
    /// Restrict scope to table paragraphs only.
    #[serde(default)]
    tables_only: Option<bool>,
    /// Remove explicit `<w:tabs>` definitions on targeted paragraphs (`action="para"`).
    #[serde(default)]
    clear_tabs: Option<bool>,
    /// Target Word compatibilityMode integer (e.g. `15`) for `action="compat"`.
    #[serde(default)]
    #[schemars(range(min = 11))]
    upgrade: Option<u64>,
    /// Alias for `upgrade` compatibilityMode integer (`action="compat"`).
    #[serde(default)]
    #[schemars(range(min = 11))]
    mode: Option<u64>,
    /// Unique visible-text anchor substring for locating a single paragraph.
    #[serde(default)]
    anchor: Option<String>,
    /// Paragraph selector after which to insert a page break or TOC/TOF/LOT field.
    #[serde(default)]
    after: Option<String>,
    /// Target OOXML style ID for `action="style_set"`.
    #[serde(default)]
    style_id: Option<String>,
    /// Latin font family name (e.g. `Times New Roman`).
    #[serde(default)]
    font: Option<String>,
    /// East Asian font family name (e.g. `SimSun`).
    #[serde(default)]
    east_asia: Option<String>,
    /// Font rename specification `"FROM=TO"` for `action="replace_font"` or `action="text"`.
    #[serde(default)]
    replace_font: Option<String>,
    /// Font size in points or Chinese size keyword (e.g. `12`, `"10.5pt"`, `"12pt"`).
    #[serde(default)]
    size: Option<NumberOrString>,
    /// Hex RGB text or border color (e.g. `"000000"`, `"#1F4E79"`).
    #[serde(default)]
    color: Option<String>,
    /// Set or clear bold formatting.
    #[serde(default)]
    bold: Option<bool>,
    /// Set or clear italic formatting.
    #[serde(default)]
    italic: Option<bool>,
    /// Set, clear, or remove all-caps formatting (`true`, `false`, `"clear"`).
    #[serde(default)]
    caps: Option<BoolOrString>,
    /// Underline style (e.g. `"single"`, `"double"`, `"none"`).
    #[serde(default)]
    underline: Option<String>,
    /// Highlight color name (e.g. `"yellow"`, `"none"`).
    #[serde(default)]
    highlight: Option<String>,
    /// Strip explicit character spacing (`<w:spacing>`) and horizontal scale (`<w:w>`) overrides.
    #[serde(default)]
    clear_char_spacing: Option<bool>,
    /// Synchronize font changes into `word/numbering.xml` list level properties.
    #[serde(default)]
    sync_numbering: Option<bool>,
    /// Paragraph alignment (`left`, `center`, `right`, `both`, `justify`).
    #[serde(default)]
    align: Option<String>,
    /// Line spacing specification (e.g. `"1.5"`, `"2.0"`, `"20pt"`, `"exact:22pt"`).
    #[serde(default)]
    line_spacing: Option<String>,
    /// Space before paragraph in points as a number or pt string (e.g. `0`, `"6pt"`).
    #[serde(default)]
    space_before: Option<NumberOrString>,
    /// Space after paragraph in points as a number or pt string (e.g. `6`, `"6pt"`).
    #[serde(default)]
    space_after: Option<NumberOrString>,
    /// First-line indent length (e.g. `"2ch"`, `"0.5in"`, `"21pt"`, `"0"`).
    #[serde(default)]
    first_line: Option<String>,
    /// Hanging indent length (e.g. `"0.5in"`, `"2ch"`, `"21pt"`).
    #[serde(default)]
    hanging: Option<String>,
    /// Left paragraph indent length (e.g. `"0.5in"`, `"24pt"`).
    #[serde(default)]
    left_indent: Option<String>,
    /// Right paragraph indent length (e.g. `"0.5in"`, `"24pt"`).
    #[serde(default)]
    right_indent: Option<String>,
    /// Assign a new paragraph style ID (e.g. `"Heading1"`, `"Normal"`).
    #[serde(default)]
    set_style: Option<String>,
    /// Keep paragraph on the same page as the following paragraph (`<w:keepNext/>`).
    #[serde(default)]
    keep_next: Option<bool>,
    /// Keep all lines of the paragraph together on one page (`<w:keepLines/>`).
    #[serde(default)]
    keep_lines: Option<bool>,
    /// Force a page break before the paragraph (`<w:pageBreakBefore/>`).
    #[serde(default)]
    page_break_before: Option<bool>,
    /// Enable or disable widow/orphan line control (`<w:widowControl/>`).
    #[serde(default)]
    widow_control: Option<bool>,
    /// Enable or disable automatic CJK/Latin spacing (`<w:autoSpaceDE/>` / `<w:autoSpaceDN/>`).
    #[serde(default)]
    auto_space_cjk: Option<bool>,
    /// Enable or disable CJK kinsoku line-breaking rules (`<w:kinsoku/>`).
    #[serde(default)]
    kinsoku: Option<bool>,
    /// Enable or disable hanging overflow punctuation (`<w:overflowPunct/>`).
    #[serde(default)]
    overflow_punct: Option<bool>,
    /// Enable or disable right-to-left bidirectional paragraph layout (`<w:bidi/>`).
    #[serde(default)]
    bidi: Option<bool>,
    /// Enable or disable `<w:suppressLineNumbers/>` on targeted paragraphs.
    #[serde(default)]
    suppress_line_numbers: Option<bool>,
    /// Paragraph outline level `0..=9`, `"body"`, or `"clear"` (`action="para"`).
    #[serde(default)]
    outline_lvl: Option<StringOrInt>,
    /// Paper size preset (`a4`, `letter`) for `action="page"`.
    #[serde(default)]
    paper: Option<String>,
    /// Page orientation (`portrait`, `landscape`) for `action="page"`.
    #[serde(default)]
    orientation: Option<String>,
    #[serde(flatten)]
    margins: MarginParams,
    /// For `action="page"`: binding gutter margin in twips or length string (e.g. `284`, `"0.2in"`, `"0.5cm"`).
    #[serde(default)]
    gutter: Option<LengthMargin>,
    /// For `action="page"`: enable/disable `<w:mirrorMargins/>` in `word/settings.xml`.
    #[serde(default)]
    mirror_margins: Option<bool>,
    /// For `action="page"` or `action="page_num"`: enable/disable `<w:evenAndOddHeaders/>` in `word/settings.xml`.
    #[serde(default)]
    even_odd: Option<bool>,
    /// Line numbering mode (`continuous`, `page`, `section`, `off`) for `action="page"`.
    #[serde(default)]
    line_numbers: Option<String>,
    /// Font family for page line numbers (`action="page"`).
    #[serde(default)]
    line_number_font: Option<String>,
    /// Font size in points for page line numbers (`action="page"`).
    #[serde(default)]
    line_number_size: Option<NumberOrString>,
    /// Hex RGB color for page line numbers (`action="page"`).
    #[serde(default)]
    line_number_color: Option<String>,
    /// CJK document grid mode (`default`, `lines`, `linesAndChars`, `snapToChars`) for `action="page"`.
    #[serde(default)]
    doc_grid: Option<String>,
    /// Target lines per page for CJK document grid (`action="page"`).
    #[serde(default)]
    #[schemars(range(min = 1))]
    lines_per_page: Option<u64>,
    /// Target characters per line for CJK document grid (`action="page"`).
    #[serde(default)]
    #[schemars(range(min = 1))]
    chars_per_line: Option<u64>,
    /// Multi-column count for the section (`action="page"`).
    #[serde(default)]
    #[schemars(range(min = 1))]
    columns: Option<u64>,
    /// Spacing between columns in twips or length string (`action="page"`).
    #[serde(default)]
    col_space: Option<LengthMargin>,
    /// Draw vertical separator line between columns (`action="page"`).
    #[serde(default)]
    col_sep: Option<bool>,
    /// Built-in typography/layout preset name for `action="preset"`.
    #[serde(default)]
    preset: Option<String>,
    /// 0-based section index for page-layout actions, or heading substring filter for `text`/`para`/`math`/`clear`.
    #[serde(default)]
    section: Option<StringOrInt>,
    /// Page number format (`decimal`, `lowerRoman`, `upperRoman`, `lowerLetter`, `upperLetter`) for `action="page_num"`.
    #[serde(default)]
    format: Option<String>,
    /// Starting page number when restarting section page numbering (`action="page_num"`).
    #[serde(default)]
    #[schemars(range(min = 1))]
    restart: Option<u64>,
    /// Enable or disable different first-page header/footer (`<w:titlePg/>`) for `action="page_num"`.
    #[serde(default)]
    title_pg: Option<bool>,
    /// Field kind (`toc`, `tof`, `lot`) for `action="toc"`, or break kind (`page`, `section`, `nextPage`, `continuous`, `column`) for `action="break"`.
    #[serde(default)]
    kind: Option<String>,
    /// Optional heading title placed above a TOC/TOF/LOT field (`action="toc"`).
    #[serde(default)]
    title: Option<String>,
    /// Heading level range (e.g. `"1-3"`, `"2-4"`) for `action="toc"` or `action="toc_styles"`.
    #[serde(default)]
    levels: Option<String>,
    /// Caption label filter (e.g. `"Figure"`, `"Table"`, `"Extended Data Fig."`) for `action="toc"` (`tof`/`lot`).
    #[serde(default)]
    label: Option<String>,
    /// Pre-populate cached TOC/TOF/LOT entries in pure Rust (`action="toc"`).
    #[serde(default)]
    populate: Option<bool>,
    /// Wrap the generated TOC/TOF/LOT field in a native `<w:sdt>` gallery block (`action="toc"`).
    #[serde(default)]
    wrap_sdt: Option<bool>,
    /// Harden TOC1..TOC9 paragraph styles with dot-leader tab stops (`action="toc"`).
    #[serde(default)]
    harden_styles: Option<bool>,
    /// Set `<w:updateFields w:val="true"/>` in `word/settings.xml` (`action="toc"`).
    #[serde(default)]
    update_fields_on_open: Option<bool>,
    /// Latin font family for `action="toc_styles"` or `action="bib_style"`/`action="harden_bib_style"`.
    #[serde(default)]
    latin_font: Option<String>,
    /// East Asian font family for `action="toc_styles"` or `action="bib_style"`/`action="harden_bib_style"`.
    #[serde(default)]
    cjk_font: Option<String>,
    /// For `action="math"`: convert ASCII `-` inside `<m:t>` to Unicode minus (U+2212); defaults to false.
    #[serde(default)]
    fix_minus: Option<bool>,
    /// For `action="math"`: normalize `<m:sty>` and split merged operator/Roman-identifier math runs; defaults to true.
    #[serde(default)]
    normalize_sty: Option<bool>,
    /// For `action="math"`: strictly convert ASCII `-` inside `<m:t>` to Unicode minus (U+2212) without mutating `<m:sty>` or font tags; defaults to false.
    #[serde(default)]
    only_minus: Option<bool>,
    /// For `action="math"`: additional tokens to force upright (`<m:sty m:val="p"/>`), comma-separated string or array (e.g. `"O,A,c"`).
    #[serde(default)]
    upright_tokens: Option<StringOrArray>,
    /// Watermark text for `action="watermark"`.
    #[serde(default)]
    text: Option<String>,
    /// Watermark rotation angle in degrees for `action="watermark"`.
    #[serde(default)]
    angle: Option<i64>,
    /// Remove existing watermark or page border when true (`action="watermark"` or `action="page_border"`).
    #[serde(default)]
    clear: Option<bool>,
    /// Page border thickness in eighths of a point (`action="page_border"`).
    #[serde(default)]
    #[schemars(range(min = 1))]
    sz: Option<u64>,
    /// Page border spacing offset in points (`action="page_border"`).
    #[serde(default)]
    space: Option<u64>,
    /// Page border anchor reference (`page` or `text`) for `action="page_border"`.
    #[serde(default)]
    offset_from: Option<PageBorderOffsetFrom>,
    /// Hanging indent in twips or length string for `action="bib_style"`/`action="harden_bib_style"`.
    #[serde(default)]
    hanging_indent: Option<LengthMargin>,
    /// Space before bibliography paragraphs in twips (`action="bib_style"`/`action="harden_bib_style"`).
    #[serde(default)]
    space_before_twips: Option<u64>,
    /// Space after bibliography paragraphs in twips (`action="bib_style"`/`action="harden_bib_style"`).
    #[serde(default)]
    space_after_twips: Option<u64>,
    /// Keep bilingual bibliography entry pairs together with `<w:keepNext/>` (`action="bib_style"`/`action="harden_bib_style"`).
    #[serde(default)]
    keep_next_bilingual: Option<bool>,
    /// Source font family name for `action="replace_font"`.
    #[serde(default)]
    from: Option<String>,
    /// Replacement font family name for `action="replace_font"`.
    #[serde(default)]
    to: Option<String>,
    /// Create the target style in `word/styles.xml` if it does not yet exist (`action="style_set"`/`action="bib_style"`).
    #[serde(default)]
    create_if_missing: Option<bool>,
    /// Also create or harden the `Zotero Bibliography` style alongside `Bibliography` (`action="bib_style"`/`action="harden_bib_style"`).
    #[serde(default)]
    create_zotero_bibliography: Option<bool>,
    /// Emit OOXML property Track Changes (`<w:rPrChange>`/`<w:pPrChange>`/`<w:sectPrChange>`) for `text`/`para`/`page`/`preset` actions.
    #[serde(default)]
    track: Option<bool>,
    /// Author name for Track Changes when `track=true`.
    #[serde(default)]
    author: Option<String>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxReviewAcceptAllParams {
    /// Path to the `.docx` file to process.
    file: String,
    /// Review bulk action (`accept` or `reject`; default `accept`).
    #[serde(default)]
    action: Option<ReviewAcceptAllAction>,
    /// Also remove all reviewer comments from the package.
    #[serde(default)]
    strip_comments: Option<bool>,
    /// Optional OOXML part selector to scope revision resolution (`body`, `header1`, `footnotes`, etc.).
    #[serde(default)]
    part: Option<String>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxBatchParams {
    /// Path to the `.docx` file to edit atomically.
    file: String,
    /// Ordered sequence of typed `BatchOp` operations executed in one validated atomic transaction.
    ops: Vec<BatchOp>,
    /// Default Track Changes toggle for batch operations that support tracked revisions (legacy alias: `track_changes`).
    #[serde(default, alias = "track_changes")]
    track: Option<bool>,
    /// Default author name recorded on Track Changes revisions and comments.
    #[serde(default)]
    author: Option<String>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxEqXrefParams {
    /// Target `.docx` file path (or primary source document for `action="sync_frontmatter"`).
    #[serde(default)]
    file: Option<String>,
    /// Source `.docx` file path for `action="sync_frontmatter"`.
    #[serde(default)]
    source: Option<String>,
    /// Single target `.docx` file path for `action="sync_frontmatter"`.
    #[serde(default)]
    target: Option<String>,
    /// List of target `.docx` file paths for `action="sync_frontmatter"`.
    #[serde(default)]
    targets: Option<Vec<String>>,
    /// Number of leading front-matter paragraphs to compare or sync (`action="sync_frontmatter"`).
    #[serde(default)]
    #[schemars(range(min = 1))]
    paragraphs: Option<u64>,
    /// Check front-matter parity without writing changes (`action="sync_frontmatter"`).
    #[serde(default)]
    check_only: Option<bool>,
    /// Equation and cross-reference workflow action to perform.
    action: EqXrefAction,
    /// Equation numbering style (`auto`, `flat`, `chapter`) for `sync`/`link`.
    #[serde(default)]
    numbering: Option<NumberingKind>,
    /// LaTeX expression for `action="insert_numbered"`.
    #[serde(default)]
    latex: Option<String>,
    /// Paragraph selector after which to insert a numbered equation (`action="insert_numbered"`).
    #[serde(default)]
    after: Option<String>,
    /// Paragraph selector before which to insert a numbered equation (`action="insert_numbered"`).
    #[serde(default)]
    before: Option<String>,
    /// Optional bookmark label for `action="insert_numbered"`.
    #[serde(default)]
    label: Option<String>,
    /// Numbered equation layout (`tabs` or `table`) for `action="insert_numbered"`.
    #[serde(default)]
    layout: Option<EqLayout>,
    /// Emit native Word `SEQ Equation` field numbering (`action="insert_numbered"`).
    #[serde(default)]
    seq: Option<bool>,
    /// Regenerate offline Zotero citation preview text during `action="sync_fields"`.
    #[serde(default)]
    offline_cite_preview: Option<bool>,
    /// Citation preview style slug when `offline_cite_preview=true` (`action="sync_fields"`).
    #[serde(default)]
    cite_style: Option<String>,
    /// Trigger Microsoft Word field refresh via macOS bridge (`action="sync_fields"`).
    #[serde(default)]
    word_refresh: Option<bool>,
    /// Trigger Zotero Desktop citation refresh (`action="sync_fields"`).
    #[serde(default)]
    zotero_refresh: Option<bool>,
    /// Custom Zotero HTTP bridge port when `zotero_refresh=true`.
    #[serde(default)]
    zotero_port: Option<i64>,
    /// Set `<w:updateFields w:val="true"/>` in `word/settings.xml` (`action="sync_fields"`).
    #[serde(default)]
    update_fields_on_open: Option<bool>,
    #[serde(flatten)]
    track: TrackAuthorParams,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxReviewListParams {
    /// Path to the `.docx` file to inspect revisions in.
    file: String,
    /// Aggregate per-author word deltas and paragraph hotspots instead of listing individual revisions.
    #[serde(default)]
    summary: Option<bool>,
    /// Output format when `summary=true` (`md` or `json`).
    #[serde(default)]
    format: Option<ReviewSummaryFormat>,
    /// Filter revisions by author name.
    #[serde(default)]
    author: Option<String>,
    /// Optional OOXML part selector (`body`, `header1`, `footnotes`, etc.).
    #[serde(default)]
    part: Option<String>,
    #[serde(flatten)]
    scope: ScopeFilterParams,
    #[serde(flatten)]
    page: PaginationParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxReviewAcceptParams {
    /// Path to the `.docx` file to edit.
    file: String,
    /// Action mode (`accept` selectively accepts revisions; `export_clean` writes a clean submission copy).
    #[serde(default)]
    action: Option<ReviewAcceptAction>,
    /// Revision `w:id` values (strings or integers) to accept.
    #[serde(default)]
    ids: Option<StringOrIntArray>,
    /// Accept only revisions authored by this reviewer name.
    #[serde(default)]
    author: Option<String>,
    /// Optional OOXML part selector to scope revision acceptance.
    #[serde(default)]
    part: Option<String>,
    /// Strip hidden text runs (`<w:vanish/>`/`<w:webHidden/>`) when `action="export_clean"`.
    #[serde(default)]
    strip_hidden: Option<bool>,
    /// Strip reviewer comments when `action="export_clean"`.
    #[serde(default)]
    strip_comments: Option<bool>,
    /// Normalize review highlight/text colors when `action="export_clean"`.
    #[serde(default)]
    normalize_review_colors: Option<bool>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxReviewRejectParams {
    /// Path to the `.docx` file to edit.
    file: String,
    /// Revision `w:id` values (strings or integers) to reject.
    #[serde(default)]
    ids: Option<StringOrIntArray>,
    /// Reject only revisions authored by this reviewer name.
    #[serde(default)]
    author: Option<String>,
    /// Reject all Track Changes revisions in the targeted part(s).
    #[serde(default)]
    all: Option<bool>,
    /// Optional OOXML part selector to scope revision rejection.
    #[serde(default)]
    part: Option<String>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxDiffParams {
    /// Path to the baseline (older) `.docx` file.
    old_file: String,
    /// Path to the revised (newer) `.docx` file.
    new_file: String,
    /// Destination `.docx` path for the redlined comparison document.
    output: String,
    /// Author name recorded on generated Track Changes diff revisions.
    #[serde(default)]
    author: Option<String>,
    #[serde(flatten)]
    guard: WriteGuardParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxMergeParams {
    /// Workflow action (`merge` concatenates documents, `split` extracts parts, `merge_feedback` 3-way merges co-author edits).
    #[serde(default)]
    action: Option<MergeAction>,
    /// Base `.docx` path for `action="merge"` or common ancestor for `action="merge_feedback"`.
    #[serde(default)]
    base: Option<String>,
    /// Target `.docx` receiving co-author feedback (`action="merge_feedback"`).
    #[serde(default)]
    into: Option<String>,
    /// Co-author revised `.docx` providing Track Changes and comments (`action="merge_feedback"`).
    #[serde(default)]
    from: Option<String>,
    /// Source `.docx` path for `action="split"`.
    #[serde(default)]
    file: Option<String>,
    /// Ordered list of `.docx` part files to append onto `base` (`action="merge"`).
    #[serde(default)]
    #[schemars(length(min = 1))]
    parts: Option<Vec<String>>,
    /// Destination directory for generated `.docx` part files (`action="split"`).
    #[serde(default)]
    out_dir: Option<String>,
    /// Automatic split boundary (`heading1`, `heading2`, or `section`) for `action="split"`.
    #[serde(default)]
    split_by: Option<SplitByMode>,
    /// Explicit comma-separated paragraph ranges for `action="split"` (e.g. `"p0..p10,p11..p25"`).
    #[serde(default)]
    ranges: Option<String>,
    /// Filename prefix for split output `.docx` files (`action="split"`).
    #[serde(default)]
    prefix: Option<String>,
    /// Boundary break inserted between merged documents (`page`, `section`, or `none`) for `action="merge"`.
    #[serde(default, rename = "break")]
    r#break: Option<MergeBreakKind>,
    /// Preserve incoming part styles instead of remapping to base styles (`action="merge"`).
    #[serde(default)]
    preserve_styles: Option<bool>,
    /// Merge only comments (skipping Track Changes) during `action="merge_feedback"`.
    #[serde(default)]
    comments_only: Option<bool>,
    /// Overwrite existing split output files in `out_dir` when true (`action="split"`).
    #[serde(default)]
    force: Option<bool>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxFootnoteParams {
    /// Path to the `.docx` file.
    file: String,
    /// Footnote/endnote operation (`list`, `add`, `delete`, `convert`, or `props`).
    action: FootnoteAction,
    /// Target paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`) for `action="add"`.
    #[serde(default)]
    para: Option<String>,
    /// Unique visible-text anchor substring identifying the target paragraph (`action="add"`).
    #[serde(default)]
    anchor: Option<String>,
    /// Substring within the paragraph after which to place the note reference (`action="add"`).
    #[serde(default)]
    after: Option<String>,
    /// Body text of the footnote or endnote (`action="add"`).
    #[serde(default)]
    text: Option<String>,
    /// Numeric note ID for `action="delete"` or `action="convert"`.
    #[serde(default)]
    id: Option<i64>,
    /// Convert all notes of the source kind when `action="convert"`.
    #[serde(default)]
    all: Option<bool>,
    /// Destination note kind (`footnote` or `endnote`) for `action="convert"`.
    #[serde(default)]
    to: Option<NoteKindArg>,
    /// Note kind (`footnote` or `endnote`) targeted by `action="props"`.
    #[serde(default)]
    kind: Option<NoteKindArg>,
    /// 0-based section index for `action="props"`.
    #[serde(default)]
    section: Option<u64>,
    /// Numbering restart policy (`continuous`, `each-sect`, `each-page`, `eachSect`, `eachPage`) for `action="props"`.
    #[serde(default)]
    restart: Option<FootnoteRestartMode>,
    /// Note numbering format (`decimal`, `lowerRoman`, `upperRoman`, `lowerLetter`, `upperLetter`, `chicago`) for `action="props"`.
    #[serde(default)]
    num_fmt: Option<FootnoteNumFmt>,
    /// Starting note number for `action="props"`.
    #[serde(default)]
    #[schemars(range(min = 1))]
    num_start: Option<u64>,
    /// Target endnotes (`word/endnotes.xml`) instead of footnotes for `add`/`delete`.
    #[serde(default)]
    endnote: Option<bool>,
    /// Allow deleting a note containing live citation fields (`action="delete"`).
    #[serde(default)]
    allow_citation_delete: Option<bool>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCommentsResolveParams {
    /// Path to the `.docx` file.
    file: String,
    /// Comment ID to mark resolved or reopen.
    id: String,
    /// Reopen a previously resolved comment when true.
    #[serde(default)]
    reopen: Option<bool>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCommentsDeleteParams {
    /// Path to the `.docx` file.
    file: String,
    /// Comment ID to delete.
    id: String,
    /// Also delete all threaded reply comments descending from `id`.
    #[serde(default)]
    cascade: Option<bool>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxSanitizeParams {
    /// Path to the `.docx` file to inspect or sanitize.
    file: String,
    /// Audit metadata, macros, remote templates, and tracking links without modifying the file.
    #[serde(default)]
    inspect_only: Option<bool>,
    /// Replacement author name used to anonymize Track Changes revisions and comments.
    #[serde(default)]
    anonymize_authors: Option<String>,
    /// Strip OOXML revision-save ID (`w:rsid*`) attributes across XML parts.
    #[serde(default)]
    strip_rsids: Option<bool>,
    /// Remove unreferenced media files and dangling relationships from the package.
    #[serde(default)]
    prune_unused_media: Option<bool>,
    /// Deduplicate colliding `wp:docPr/@id` attributes across DrawingML shapes and figures.
    #[serde(default)]
    fix_docpr_ids: Option<bool>,
    /// Strip VBA macro binaries (`word/vbaProject.bin`) and macro relationships.
    #[serde(default)]
    strip_macros: Option<bool>,
    /// Remove external remote `attachedTemplate` relationships from `word/settings.xml`.
    #[serde(default)]
    strip_external_templates: Option<bool>,
    /// Strip UTM/tracking query parameters and dangerous external hyperlink schemes.
    #[serde(default)]
    strip_tracking_links: Option<bool>,
    /// Remove hidden text runs (`<w:vanish/>` and `<w:webHidden/>`).
    #[serde(default)]
    strip_hidden_text: Option<bool>,
    /// Clear `<w:updateFields/>` and `w:dirty="true"` flags on fields.
    #[serde(default)]
    clear_update_fields: Option<bool>,
    /// Explicitly strip (true) or preserve (false) `core.xml`/`app.xml` metadata; defaults to preserving metadata when maintenance-only flags are set.
    #[serde(default)]
    strip_metadata: Option<bool>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxLinkParams {
    /// Path to the `.docx` file.
    file: String,
    /// Hyperlink operation (`list`, `add`, `update`, or `check`).
    action: LinkAction,
    /// Target paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`) for `action="add"`.
    #[serde(default)]
    para: Option<String>,
    /// Unique visible-text anchor substring identifying the target paragraph (`action="add"`).
    #[serde(default)]
    anchor: Option<String>,
    /// Visible substring to wrap in a hyperlink (`action="add"`).
    #[serde(default)]
    target_text: Option<String>,
    /// Destination URL for `action="add"`.
    #[serde(default)]
    url: Option<String>,
    /// Existing target URL to match when updating hyperlinks (`action="update"`).
    #[serde(default)]
    old_url: Option<String>,
    /// Replacement target URL (`action="update"`).
    #[serde(default)]
    new_url: Option<String>,
    /// OOXML relationship ID (e.g. `"rId12"`) to match for `action="update"` (legacy alias: `rid`).
    #[serde(default, alias = "rid")]
    r_id: Option<RelationshipId>,
    /// Also update visible hyperlink display text when it matches `old_url` (`action="update"`).
    #[serde(default)]
    update_text: Option<bool>,
    /// Explicit replacement visible text for updated hyperlinks (`action="update"`).
    #[serde(default)]
    new_text: Option<String>,
    /// Optional OOXML part selector (`body`, `all`, `header1`, `footer1`, `footnotes`, `endnotes`, or `word/...`).
    #[serde(default)]
    part: Option<String>,
    /// Skip creating a session backup copy when saving mutations.
    #[serde(default)]
    no_backup: Option<bool>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxExportParams {
    /// Path to the `.docx` (or `.pdf` for `action="pages"`) file to export.
    file: String,
    /// Export format action (`pdf`, `pages` PNG rendering, or `md` GFM Markdown).
    action: ExportAction,
    /// Destination directory for rendered page PNGs (`action="pages"`).
    #[serde(default)]
    out_dir: Option<String>,
    /// Directory into which embedded media assets are extracted during `action="md"`.
    #[serde(default)]
    extract_media: Option<String>,
    /// Track Changes view mode (`final`, `original`, or `markup`) for `action="md"`.
    #[serde(default)]
    view: Option<ReadViewMode>,
    /// Prepend YAML frontmatter from `docProps/core.xml` during `action="md"`.
    #[serde(default)]
    frontmatter: Option<bool>,
    /// Append reviewer comments to Markdown output during `action="md"`.
    #[serde(default)]
    include_comments: Option<bool>,
    /// Optional heading substring to export only a single section (`action="md"`).
    #[serde(default)]
    section: Option<String>,
    /// Rendering resolution in dots per inch for `action="pages"` (default 150).
    #[serde(default)]
    #[schemars(range(min = 1))]
    dpi: Option<u64>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCiteBibInitParams {
    /// Path to the `.docx` file.
    file: String,
    /// Optional paragraph selector or heading anchor after which to insert the bibliography field.
    #[serde(default)]
    after: Option<String>,
    /// Optional CSL style identifier or URL to sync into `ZOTERO_PREF_*`.
    #[serde(default)]
    style: Option<String>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCiteEditParams {
    /// Path to the `.docx` file.
    file: String,
    /// Citation editing action (`edit`, `remove`, `merge`, `repair`, or `relink`; default `edit`).
    #[serde(default)]
    action: Option<CiteEditAction>,
    /// Target citation field identifier (`citationID` or index) for `edit`/`remove`.
    #[serde(default)]
    field: Option<String>,
    /// Multiple citation field identifiers for batch `remove` or `merge`.
    #[serde(default)]
    fields: Option<Vec<String>>,
    /// Alias for `fields` specifying citation field IDs.
    #[serde(default)]
    field_ids: Option<Vec<String>>,
    /// Zotero item keys or DOIs to remove (`action="remove"`) or match (`action="relink"`).
    #[serde(default)]
    keys: Option<Vec<String>>,
    /// Explicit list of citation field IDs to merge into one cluster (`action="merge"`).
    #[serde(default)]
    merge_fields: Option<Vec<String>>,
    /// Automatically merge adjacent Zotero citation fields in the same paragraph (`action="merge"`).
    #[serde(default)]
    merge_adjacent: Option<bool>,
    /// Built-in citation preview style mode used when refreshing display text.
    #[serde(default)]
    style_mode: Option<CiteStyleMode>,
    /// Zotero item keys, DOIs, or BibTeX keys to append to the citation field (`action="edit"`).
    #[serde(default)]
    append_keys: Option<Vec<String>>,
    /// Zotero item keys or IDs to remove from the citation field (`action="edit"`).
    #[serde(default)]
    remove_keys: Option<Vec<String>>,
    /// For `action="edit"` with `remove_keys`, delete the entire citation field when removing all items.
    #[serde(default)]
    allow_delete: Option<bool>,
    /// Refresh visible citation preview text after editing or merging.
    #[serde(default)]
    sync_previews: Option<bool>,
    /// Clean up stray surrounding whitespace when removing citation fields (`action="remove"`).
    #[serde(default)]
    trim_whitespace: Option<bool>,
    /// Page/section locator value to set on citation items.
    #[serde(default)]
    locator: Option<String>,
    /// CSL locator label type (e.g. `page`, `figure`).
    #[serde(default)]
    label: Option<String>,
    /// Text prefix placed before the citation item.
    #[serde(default)]
    prefix: Option<String>,
    /// Text suffix placed after the citation item.
    #[serde(default)]
    suffix: Option<String>,
    /// Suppress author name in author-year citation styles.
    #[serde(default)]
    suppress_author: Option<bool>,
    /// Per-item CSL specification objects to append.
    #[serde(default)]
    item_specs: Option<Vec<JsonObject>>,
    /// Per-item CSL attribute patch objects to update existing items in place.
    #[serde(default)]
    update_attrs: Option<Vec<JsonObject>>,
    #[serde(flatten)]
    zotero: ZoteroSourceParams,
    /// Citation style identifier or slug.
    #[serde(default)]
    style: Option<String>,
    /// Unwrap Track Changes `<w:ins>`/`<w:del>` wrappers colliding with citation fields (`action="repair"`).
    #[serde(default)]
    unwrap_track_hazards: Option<bool>,
    /// Harden bibliography paragraph styles during repair (`action="repair"`).
    #[serde(default)]
    harden_bib_style: Option<bool>,
    #[serde(flatten)]
    track: TrackAuthorParams,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxCiteSyncPreviewParams {
    /// Target `.docx` file path (or source `.bib`/`.ris`/CSL-JSON file for `action="import"`).
    #[serde(default)]
    file: Option<String>,
    /// Multiple source bibliography files for `action="import"`.
    #[serde(default)]
    files: Option<Vec<String>>,
    /// Citation preview, style, preference, repair, or Zotero import workflow action.
    #[serde(default)]
    action: Option<CiteSyncPreviewAction>,
    /// Built-in preview style mode (`nature`, `author-year`, `gbt7714-numeric`, `gbt7714-author-year`, `ieee`, `apa7`).
    #[serde(default)]
    style_mode: Option<CiteStyleMode>,
    /// Also regenerate visible citation preview text during `switch_style` or `sync_itemdata`.
    #[serde(default)]
    sync_preview: Option<bool>,
    /// Also regenerate the `ADDIN ZOTERO_BIBL` bibliography preview block.
    #[serde(default)]
    with_bib: Option<bool>,
    /// Enable bilingual EN/ZH bibliography formatting (e.g. GB/T 7714 bilingual conventions).
    #[serde(default)]
    bilingual: Option<bool>,
    /// Author surname casing override (`upper` or `title`).
    #[serde(default)]
    author_case: Option<AuthorCase>,
    /// Path to a CSL-JSON file providing updated item metadata (`action="sync_itemdata"`).
    #[serde(default)]
    from_json: Option<String>,
    /// Inline CSL-JSON item metadata as a JSON string, object, or array of objects (`action="sync_itemdata"`).
    #[serde(default)]
    items_json: Option<ItemsJsonInput>,
    /// Detach stale live Zotero DB URIs from embedded citations (`action="sync_itemdata"`).
    #[serde(default)]
    detach_stale_uris: Option<bool>,
    /// Specific Zotero item URI or array of URIs to detach (`action="sync_itemdata"`).
    #[serde(default)]
    detach_uris: Option<StringOrArray>,
    /// Paragraph selector after which to auto-initialize a bibliography field if missing.
    #[serde(default)]
    init_bib_after: Option<String>,
    #[serde(flatten)]
    zotero: ZoteroSourceParams,
    /// Target Zotero collection name or path (`action="import"` or DB lookup).
    #[serde(default)]
    collection: Option<String>,
    /// Tags to attach to imported Zotero items (`action="import"`).
    #[serde(default)]
    tags: Option<Vec<String>>,
    /// Local Zotero Desktop HTTP connector port (`action="import"`, default 23119).
    #[serde(default)]
    port: Option<i64>,
    /// Skip importing items whose DOI/title already exist in Zotero (`action="import"`).
    #[serde(default)]
    skip_duplicates: Option<bool>,
    /// Split combined CJK author strings into family/given name fields (`action="import"`).
    #[serde(default)]
    split_cjk_names: Option<bool>,
    /// Infer BCP-47 item language tags automatically (`action="import"`).
    #[serde(default)]
    auto_language: Option<bool>,
    /// Unwrap Track Changes wrappers colliding with citation fields (`action="repair"`).
    #[serde(default)]
    unwrap_track_hazards: Option<bool>,
    /// Harden bibliography paragraph styles during repair or style switch.
    #[serde(default)]
    harden_bib_style: Option<bool>,
    /// Format numeric citation previews as superscript.
    #[serde(default)]
    superscript: Option<bool>,
    /// CSL style slug, file path, or URL (`switch_style`, `prefs_set`, `styles_info`, `styles_remove`).
    #[serde(default)]
    style: Option<String>,
    /// Path to a local `.csl` file used for preview formatting or style switching.
    #[serde(default)]
    csl: Option<String>,
    /// Style reference alias for `switch_style` or `styles_info`.
    #[serde(default)]
    style_ref: Option<String>,
    /// Directory storing installed local `.csl` style files.
    #[serde(default)]
    styles_dir: Option<String>,
    /// CSL style slug or download URL (`action="styles_fetch"`).
    #[serde(default)]
    slug_or_url: Option<String>,
    /// CSL style slug (`styles_info`, `styles_remove`, `styles_fetch`).
    #[serde(default)]
    slug: Option<String>,
    /// Source file or URL for `styles_install` or `styles_fetch`.
    #[serde(default)]
    source: Option<String>,
    /// Custom CSL repository base URL for remote style fetching.
    #[serde(default)]
    repo_url: Option<String>,
    /// Custom CSL style index URL for remote style search.
    #[serde(default)]
    index_url: Option<String>,
    /// Permit plain HTTP URLs when fetching remote CSL styles (default false; HTTPS only).
    #[serde(default)]
    allow_http: Option<bool>,
    /// Search remote CSL repository index instead of only local styles (`action="styles_search"`).
    #[serde(default)]
    remote: Option<bool>,
    /// Automatically fetch missing CSL styles from the remote repository during `action="switch_style"`.
    #[serde(default)]
    auto_fetch: Option<bool>,
    /// Maximum number of styles to return (`styles_list` / `styles_search`).
    #[serde(default)]
    #[schemars(range(min = 1))]
    limit: Option<u64>,
    /// Search query string for `action="styles_search"`.
    #[serde(default)]
    query: Option<String>,
    /// Local `.csl` file path to install (`action="styles_install"`).
    #[serde(default)]
    csl_file: Option<String>,
    /// Explicit bibliography input format override (`bib`, `ris`, `json`) for `action="import"`.
    #[serde(default)]
    format: Option<String>,
    /// List only built-in CSL styles (`action="styles_list"`).
    #[serde(default)]
    builtin_only: Option<bool>,
    /// CSL locale code (e.g. `"en-US"`, `"zh-CN"`) for `action="prefs_set"`.
    #[serde(default)]
    locale: Option<String>,
    /// Whether `ZOTERO_PREF_*` marks the document as containing a bibliography (`action="prefs_set"`).
    #[serde(default)]
    has_bibliography: Option<bool>,
    /// Delay automatic Zotero citation refreshes in Word (`action="prefs_set"`).
    #[serde(default)]
    delay_citation_updates: Option<bool>,
    /// Enable MEDLINE automatic journal title abbreviations in Zotero (`action="prefs_set"`).
    #[serde(default)]
    automatic_journal_abbreviations: Option<bool>,
    /// Store reference metadata inside the `.docx` document (`action="prefs_set"`).
    #[serde(default)]
    store_references: Option<bool>,
    /// Zotero field storage format (`Field` or `Bookmark`) for `action="prefs_set"`.
    #[serde(default)]
    field_type: Option<String>,
    /// Note placement mode (`0` footnotes, `1` endnotes) for note-based styles (`action="prefs_set"`).
    #[serde(default)]
    note_type: Option<String>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxListParams {
    /// Path to the `.docx` file.
    file: String,
    /// List operation (`ls` inspects lists, `add` inserts a list, `restart` restarts numbering on a range).
    action: ListAction,
    /// List numbering style (`bullet`, `decimal`, or `outline`) for `action="add"`.
    #[serde(default)]
    kind: Option<ListKind>,
    /// Paragraph selector after which to insert the list (`action="add"`).
    #[serde(default)]
    after: Option<String>,
    /// Ordered list item strings (prefix with spaces/tabs for nested levels) for `action="add"`.
    #[serde(default)]
    items: Option<Vec<String>>,
    /// Existing `w:numId` to continue numbering from (`action="add"`).
    #[serde(default)]
    #[schemars(range(min = 1))]
    num_id: Option<u64>,
    /// Restart list numbering at `start` (default 1) instead of continuing (`action="add"`).
    #[serde(default)]
    restart: Option<bool>,
    /// Starting number for restarted numbering (`action="add"` or `action="restart"`).
    #[serde(default)]
    start: Option<u64>,
    /// Paragraph range to restart list numbering on (e.g. `"p5..p9"`) for `action="restart"`.
    #[serde(default)]
    range: Option<String>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxHeaderFooterParams {
    /// Path to the `.docx` file.
    file: String,
    /// Header/footer operation (`list`, `set`, or `unlink`).
    action: HeaderFooterAction,
    /// Target slot (`header` or `footer`).
    #[serde(default)]
    slot: Option<HeaderFooterSlotArg>,
    /// 0-based section index (default 0).
    #[serde(default)]
    section: Option<u64>,
    /// Header/footer variant (`default`, `first`, or `even`; default `default`).
    #[serde(default)]
    kind: Option<HeaderFooterKind>,
    /// Text content (supports `{{PAGE}}`, `{{NUMPAGES}}`, and `{{STYLEREF:...}}` tokens) for `action="set"`.
    #[serde(default)]
    text: Option<String>,
    /// Paragraph alignment (`left`, `center`, `right`, `both`) for `action="set"`.
    #[serde(default)]
    align: Option<HeaderFooterAlign>,
    /// Append a native Word `PAGE` field (`action="set"`).
    #[serde(default)]
    page_num: Option<bool>,
    /// Append a native Word `NUMPAGES` field (`action="set"`).
    #[serde(default)]
    num_pages: Option<bool>,
    /// Insert a native Word `STYLEREF` field referencing the given style name (`action="set"`).
    #[serde(default)]
    style_ref: Option<String>,
    /// Enable or disable different first-page header/footer (`<w:titlePg/>`) on this section.
    #[serde(default)]
    title_pg: Option<bool>,
    /// Enable or disable `<w:evenAndOddHeaders/>` in `word/settings.xml`.
    #[serde(default)]
    even_odd: Option<bool>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxSdtParams {
    /// Path to the `.docx` file.
    file: String,
    /// Content Control operation (`list`, `get`, or `set`).
    action: SdtAction,
    /// 0-based `<w:sdt>` Content Control index.
    #[serde(default)]
    idx: Option<u64>,
    /// Content Control `<w:id w:val="..."/>` selector.
    #[serde(default)]
    id: Option<String>,
    /// Content Control `<w:tag w:val="..."/>` selector.
    #[serde(default)]
    tag: Option<String>,
    /// Content Control `<w:alias w:val="..."/>` selector.
    #[serde(default)]
    alias: Option<String>,
    /// Replacement text written into `<w:sdtContent>` for `action="set"`.
    #[serde(default)]
    text: Option<String>,
    /// Override safety guard on locked or citation Content Controls when true (`action="set"`).
    #[serde(default)]
    force: Option<bool>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxBookmarkParams {
    /// Path to the `.docx` file.
    file: String,
    /// Bookmark operation (`list`, `add`, or `delete`).
    action: BookmarkAction,
    /// Include internal hidden `_GoBack`/`_Ref` bookmarks when `action="list"`.
    #[serde(default)]
    all: Option<bool>,
    /// Target paragraph selector (`p10`, `id:<paraId>`) for `action="add"`.
    #[serde(default)]
    para: Option<String>,
    /// Unique visible-text anchor substring identifying the target paragraph (`action="add"`).
    #[serde(default)]
    anchor: Option<String>,
    /// Bookmark name (`w:name`) to add or delete.
    #[serde(default)]
    name: Option<String>,
    /// Numeric bookmark `w:id` selector for `action="delete"`.
    #[serde(default)]
    id: Option<String>,
    /// Optional substring within the paragraph to wrap in the bookmark (`action="add"`).
    #[serde(default)]
    text: Option<String>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxMetaParams {
    /// Path to the `.docx` file.
    file: String,
    /// Metadata operation (`get` reads properties, `set` updates properties, `style_import` imports styles/theme from `from`, `protect_get`/`protect_set`/`protect_clear` manage `<w:documentProtection>`, `restore_backup` restores from the rolling session backup).
    action: MetaAction,
    /// Document title (`dc:title`) for `action="set"`.
    #[serde(default)]
    title: Option<String>,
    /// Document author/creator (`dc:creator`) for `action="set"`.
    #[serde(default)]
    creator: Option<String>,
    /// Document subject (`dc:subject`) for `action="set"`.
    #[serde(default)]
    subject: Option<String>,
    /// Document description/abstract (`dc:description`) for `action="set"`.
    #[serde(default)]
    description: Option<String>,
    /// Document keywords (`cp:keywords`) for `action="set"`.
    #[serde(default)]
    keywords: Option<String>,
    /// Document category (`cp:category`) for `action="set"`.
    #[serde(default)]
    category: Option<String>,
    /// Last modified by author (`cp:lastModifiedBy`) for `action="set"`.
    #[serde(default)]
    last_modified_by: Option<String>,
    /// Company name (`app:Company`) for `action="set"`.
    #[serde(default)]
    company: Option<String>,
    /// Manager name (`app:Manager`) for `action="set"`.
    #[serde(default)]
    manager: Option<String>,
    /// Key-value map of non-Zotero custom properties (`docProps/custom.xml`) for `action="set"`.
    #[serde(default)]
    custom: Option<JsonObject>,
    /// Reference `.docx` path supplying styles/theme for `action="style_import"`.
    #[serde(default)]
    from: Option<String>,
    /// Specific style IDs to import from `from` (omit to import all non-conflicting styles) for `action="style_import"`.
    #[serde(default)]
    styles: Option<Vec<String>>,
    /// Also import `word/theme/theme1.xml` from `from` for `action="style_import"`.
    #[serde(default)]
    include_theme: Option<bool>,
    /// For `action="style_import"`: replace existing styles with matching IDs from the reference document (default false; independent of output file `overwrite`).
    #[serde(default)]
    overwrite_styles: Option<bool>,
    /// Protection mode for `action="protect_set"` (`read-only`, `comments`, `tracked-changes`, `forms`).
    #[serde(default)]
    mode: Option<ProtectMode>,
    /// Optional password for `action="protect_set"` or verification password for `action="protect_clear"` (never echoed).
    #[serde(default)]
    password: Option<String>,
    /// Current protection password required when overwriting an existing password-protected document in `action="protect_set"` (never echoed).
    #[serde(default)]
    current_password: Option<String>,
    /// Enforce formatting restrictions (`w:formatting="1"`) for `action="protect_set"`.
    #[serde(default)]
    formatting: Option<bool>,
    /// Bypass password verification when overwriting or clearing a password-protected document (`action="protect_set"` or `"protect_clear"`).
    #[serde(default)]
    force: Option<bool>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WordxChartParams {
    /// Path to the `.docx` file.
    file: String,
    /// Chart operation (`list`, `inspect`, or `update_data`).
    action: ChartAction,
    /// 0-based chart index in document order (default 0).
    #[serde(default)]
    index: Option<u64>,
    /// Updated chart title text (`action="update_data"`).
    #[serde(default)]
    title: Option<String>,
    /// 0-based chart series index to update (`action="update_data"`).
    #[serde(default)]
    series: Option<u64>,
    /// Updated series legend name (`action="update_data"`).
    #[serde(default)]
    series_name: Option<String>,
    /// Series numeric values as a comma-separated string or non-empty JSON array of finite numbers (`action="update_data"`).
    #[serde(default)]
    values: Option<ChartValues>,
    /// Category axis labels as a comma-separated string or non-empty JSON array of strings/numbers (`action="update_data"`).
    #[serde(default)]
    categories: Option<ChartCategories>,
    #[serde(flatten)]
    mutation: MutationCommonParams,
}

// ---------------------------------------------------------------------------
// Schema generation & strict JSON Schema normalization
// ---------------------------------------------------------------------------

fn is_nonstandard_numeric_format(fmt: &str) -> bool {
    matches!(
        fmt,
        "uint"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "int"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "usize"
            | "isize"
            | "float"
            | "double"
    )
}

fn is_null_schema(val: &Value) -> bool {
    val.as_object()
        .is_some_and(|m| m.len() == 1 && m.get("type").and_then(Value::as_str) == Some("null"))
}

fn normalize_schema_node(val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };

    obj.remove("$schema");
    obj.remove("$defs");
    obj.remove("definitions");

    // Strip non-standard numeric `format` hints emitted by schemars for strict JSON Schema compatibility.
    if obj
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(is_nonstandard_numeric_format)
    {
        obj.remove("format");
    }

    // Simplify nullable `type: ["...", "null"]` generated for `Option<T>` into clean non-null types.
    if let Some(Value::Array(types)) = obj.get_mut("type") {
        types.retain(|t| t.as_str() != Some("null"));
        if types.len() == 1
            && let Some(single) = types.first().cloned()
        {
            obj.insert("type".to_string(), single);
        }
    }

    // Strip `null` from `enum` lists and remove `"default": null` emitted for `Option<T>` fields.
    if let Some(Value::Array(variants)) = obj.get_mut("enum") {
        variants.retain(|v| !v.is_null());
    }
    if obj.get("default").is_some_and(Value::is_null) {
        obj.remove("default");
    }

    // Simplify nullable `anyOf: [T, {"type": "null"}]` or `oneOf: [T, {"type": "null"}]`.
    for combiner in ["anyOf", "oneOf"] {
        let unwrapped = if let Some(Value::Array(items)) = obj.get(combiner)
            && items.len() == 2
        {
            if is_null_schema(&items[0]) {
                Some(items[1].clone())
            } else if is_null_schema(&items[1]) {
                Some(items[0].clone())
            } else {
                None
            }
        } else {
            None
        };
        if let Some(mut inner) = unwrapped {
            obj.remove(combiner);
            normalize_schema_node(&mut inner);
            if let Value::Object(inner_map) = inner {
                let parent_desc = obj.get("description").cloned();
                for (k, v) in inner_map {
                    obj.entry(k).or_insert(v);
                }
                if let Some(desc) = parent_desc {
                    obj.insert("description".to_string(), desc);
                }
            }
        }
    }

    // Ensure explicit `"type": "string"` on string `const` or `enum` schemas.
    if !obj.contains_key("type") {
        if obj.get("const").is_some_and(Value::is_string) {
            obj.insert("type".to_string(), Value::String("string".to_string()));
        } else if let Some(Value::Array(variants)) = obj.get("enum")
            && !variants.is_empty()
            && variants.iter().all(Value::is_string)
        {
            obj.insert("type".to_string(), Value::String("string".to_string()));
        }
    }

    // Recursively normalize nested schema containers.
    if let Some(Value::Object(props)) = obj.get_mut("properties") {
        for (prop_name, prop_schema) in props.iter_mut() {
            normalize_schema_node(prop_schema);
            if prop_name == "op"
                && let Some(op_obj) = prop_schema.as_object_mut()
                && !op_obj.contains_key("description")
            {
                op_obj.insert(
                    "description".to_string(),
                    Value::String("Batch operation discriminator.".to_string()),
                );
            }
        }
    }

    for key in ["items", "additionalProperties"] {
        if let Some(child) = obj.get_mut(key) {
            normalize_schema_node(child);
        }
    }

    for key in ["oneOf", "anyOf", "allOf"] {
        if let Some(Value::Array(arr)) = obj.get_mut(key) {
            for item in arr.iter_mut() {
                normalize_schema_node(item);
            }
        }
    }
}

fn schema_for_tool<T: JsonSchema>() -> Value {
    let mut settings = SchemaSettings::draft2020_12();
    settings.inline_subschemas = true;
    let generator = settings.into_generator();
    let root = generator.into_root_schema_for::<T>();
    let mut val = serde_json::to_value(root).unwrap_or_else(|_| {
        json!({
            "type": "object",
            "properties": {},
            "required": []
        })
    });
    normalize_schema_node(&mut val);
    if let Some(obj) = val.as_object_mut() {
        obj.remove("title");
        obj.entry("type".to_string())
            .or_insert_with(|| Value::String("object".to_string()));
        obj.entry("properties".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        obj.entry("required".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
    }
    val
}

fn typed_tool_def<T: JsonSchema>(name: &str, description: &str) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": schema_for_tool::<T>(),
    })
}

/// Build all 50 MCP tool definitions directly from typed Rust parameter structs.
pub fn build_tool_definitions() -> Vec<Value> {
    vec![
        typed_tool_def::<WordxNewParams>(
            "wordx_new",
            "Create a new valid .docx file from embedded OOXML presets (blank, academic-en, academic-zh, nature, cover-letter), a .dotx template (from_dotx), Markdown (from_md/md), or a .dotx template populated with Markdown (from_dotx + from_md/md).",
        ),
        typed_tool_def::<WordxInspectParams>(
            "wordx_inspect",
            "Inspect .docx package parts, namespaces, mc:Ignorable integrity, math, citations, and Track Changes stats (pass fast=true to stream without full DocumentIndex allocation), or list non-lock .docx files in allowed read roots (action='list_documents').",
        ),
        typed_tool_def::<WordxOutlineParams>(
            "wordx_outline",
            "Inspect structural heading hierarchy (p_idx, paraId, style, level), section spans, and per-section table/figure counts.",
        ),
        typed_tool_def::<WordxStatsParams>(
            "wordx_stats",
            "Compute EN/CJK word counts, character counts, reading time, structural totals, optional per-section/body-only filtered breakdowns, and optionally sync docProps/app.xml.",
        ),
        typed_tool_def::<WordxReadParams>(
            "wordx_read",
            "Read .docx paragraphs, textboxes (textbox=list|read), or template placeholders (template_inspect=true) in compact JSON format with view=final|original|markup, optional part, para (string or array of selectors), range, section, style, contains, body_only, headings_only, tables_only, inline_tables, include_notes, include_comments, and cursor/byte-budget pagination.",
        ),
        typed_tool_def::<WordxSearchParams>(
            "wordx_search",
            "Search paragraphs in a .docx part (optionally scoped by para/range/section/style/contains/body_only/headings_only/tables_only) by literal substring or regex with cursor/byte-budget pagination.",
        ),
        typed_tool_def::<WordxValidateParams>(
            "wordx_validate",
            "Validate OOXML well-formedness, mc:Ignorable namespaces, duplicate ZIP entries/docPr IDs, unused media bloat, and all Zotero/EndNote/Mendeley/NoteExpress fields.",
        ),
        typed_tool_def::<WordxLintParams>(
            "wordx_lint",
            "Run general, academic, nature, or submission manuscript linter (optionally scoped by para/range/section/style/contains) with top-level profile, summary, and cursor/byte-budget pagination.",
        ),
        typed_tool_def::<WordxCommentsListParams>(
            "wordx_comments_list",
            "List review comments from word/comments.xml (action=list, default) or export threaded Response-to-Reviewers reports in Markdown/CSV/JSON (action=export).",
        ),
        typed_tool_def::<WordxTableReadParams>(
            "wordx_table_read",
            "List tables in a .docx file, read cell matrix of a table, or export normalized table data as CSV/TSV/Markdown/JSON.",
        ),
        typed_tool_def::<WordxCiteListParams>(
            "wordx_cite_list",
            "List detected citation and bibliography fields in a .docx file, export embedded Zotero/EndNote references (export=bib|ris|json), list personal/group Zotero libraries (list_libraries=true), or list filtered Zotero/bib library entries with pagination.",
        ),
        typed_tool_def::<WordxCiteDbInfoParams>(
            "wordx_cite_db_info",
            "Inspect local Zotero SQLite database discovery path, userID, item counts, and optionally personal/group libraries (list_libraries=true) (read-only).",
        ),
        typed_tool_def::<WordxCiteSearchParams>(
            "wordx_cite_search",
            "Search local Zotero SQLite (including extra field DOI/PMID/PMCID/arXiv/Citation Key, personal/group library filter, recursive collection, tag, and item type filters), Better BibTeX JSON-RPC (bbt=true), or an external .bib/.ris/.json file (read-only).",
        ),
        typed_tool_def::<WordxCiteAuditParams>(
            "wordx_cite_audit",
            "Deep cross-part citation integrity audit: duplicate citationIDs, orphan fldChars, Track Changes hazards, ZOTERO_PREF_* checks, BCP-47 language tags, modified citation lock states, live Zotero DB URI drift (check_db_uri_drift=true), in-text vs bibliography cross-checks, and missing/stale/uncited reference items (read-only).",
        ),
        typed_tool_def::<WordxFigureListParams>(
            "wordx_figure_list",
            "List DrawingML figures with paragraph index, rId, media target, and dimensions, or audit DPI/alpha/aspect-ratio/source-dir SHA-256 staleness (audit=true).",
        ),
        typed_tool_def::<WordxFormatInspectParams>(
            "wordx_format_inspect",
            "Inspect page layout (including gutter, mirror_margins, even_and_odd_headers, and per-section margins), fonts, sizes, colors, alignment (optionally scoped by para/range/section/style/contains), section breaks, style definitions, or word/fontTable.xml embedded fonts (action='fonts').",
        ),
        typed_tool_def::<WordxMathRenderParams>(
            "wordx_math_render",
            "Compile LaTeX-subset expression into native Word OMML (<m:oMath> / <m:oMathPara>), insert a section-aware numbered display equation when 'file' is provided, or list/replace/delete OMML equations via action=list|replace|delete.",
        ),
        typed_tool_def::<WordxEditReplaceTextParams>(
            "wordx_edit_replace_text",
            "Surgically replace text inside a target paragraph or textbox (including across protected <m:oMath>/field barriers via visible-text anchors or {{MATH}}/{{FIELD}}/{{BARRIER}} placeholders while keeping math & fields untouched), or inspect/fill {{key}} template placeholders across body/tables/headers/footers/notes (supporting rich markup, table-row cloning, --strict, Track Changes, and if_match).",
        ),
        typed_tool_def::<WordxEditInsertParagraphParams>(
            "wordx_edit_insert_paragraph",
            "Insert a new style-matched paragraph before/after an anchor (default action=insert), parse and append Markdown (md/md_file) blocks via PatchSet, or split an existing paragraph into two (action=split_para).",
        ),
        typed_tool_def::<WordxEditDeleteParagraphParams>(
            "wordx_edit_delete_paragraph",
            "Delete a paragraph (with Track Changes support and citation guard).",
        ),
        typed_tool_def::<WordxTableEditParams>(
            "wordx_table_edit",
            "Modify table cells, insert/append/delete rows, convert tables to text paragraphs, merge/split cells, set column widths, set row/cell/table props (including presets and horizontal alignment), evaluate/set formula fields, apply presets (three-line/apa/ieee/grid), sync/reorder/link table xrefs, or toggle checkboxes.",
        ),
        typed_tool_def::<WordxCiteInjectParams>(
            "wordx_cite_inject",
            "Inject a live Zotero CSL field, yellow placeholder, or EndNote CWYW temporary citation into body, footnotes/endnotes, or table cells (supports note_id, table/row/col, locator, label, prefix, suffix, suppress_author, and item_specs).",
        ),
        typed_tool_def::<WordxCiteUnlinkParams>(
            "wordx_cite_unlink",
            "Unlink dynamic citation fields into plain static text for journal submission.",
        ),
        typed_tool_def::<WordxFigureEditParams>(
            "wordx_figure_edit",
            "Replace figure media, insert DrawingML figure, edit properties (alt-text, title, resize/scale, wrap, align), fix margin overflows, renumber, sync auto, physically reorder/delete, or link native SEQ/REF xrefs.",
        ),
        typed_tool_def::<WordxCommentsAddParams>(
            "wordx_comments_add",
            "Add a reviewer comment (or threaded reply) anchored to a paragraph, multi-paragraph range (end_para), or target substring.",
        ),
        typed_tool_def::<WordxXrefSyncParams>(
            "wordx_xref_sync",
            "List native Word SEQ/REF cross-reference fields or sync SEQ/REF/PAGEREF & TOC/TOF/LOT display text (quiet-open by default; optional update_fields_on_open).",
        ),
        typed_tool_def::<WordxFormatApplyParams>(
            "wordx_format_apply",
            "Apply text/para/page/math formatting, inspect or upgrade w:compat mode (action=compat), package-wide font rename (replace_font), unused fontTable cleanup (clean_unused_fonts), presets, page breaks, landscape sections, page numbers, style-set, direct-formatting clear, TOC/TOF/LOT fields, TOC/Bibliography style & paragraph hardening (bib_style/harden_bib_style also clears stale paragraph w:firstLine/w:firstLineChars and normalizes <w:pPr><w:rPr>), or stray outline-level cleanup.",
        ),
        typed_tool_def::<WordxReviewAcceptAllParams>(
            "wordx_review_accept_all",
            "Accept or reject all Track Changes revisions across reviewable parts (or a specific --part) with hazard detection.",
        ),
        typed_tool_def::<WordxBatchParams>(
            "wordx_batch",
            "Execute a multi-step sequence of surgical edits as a single validated atomic transaction.",
        ),
        typed_tool_def::<WordxEqXrefParams>(
            "wordx_eq_xref",
            "Auto-sync equation numbers 1..N across <m:eqArr> #(n) and prose mentions, link into native bookmarks + SEQ/REF fields, insert a numbered display equation (action='insert_numbered'), synchronize updateFields/SEQ/REF/PAGEREF/Zotero previews (action='sync_fields'), or check/sync manuscript front-matter across target documents (action='sync_frontmatter').",
        ),
        typed_tool_def::<WordxReviewListParams>(
            "wordx_review_list",
            "List Track Changes revisions across reviewable parts (optionally scoped by para/range/section/style/contains) with pagination, or aggregate per-author word deltas and paragraph hotspots (summary=true, format=md|json).",
        ),
        typed_tool_def::<WordxReviewAcceptParams>(
            "wordx_review_accept",
            "Selectively accept Track Changes revisions matching ids, author, and/or part, or export a clean submission-ready copy (action=\"export_clean\").",
        ),
        typed_tool_def::<WordxReviewRejectParams>(
            "wordx_review_reject",
            "Selectively reject Track Changes revisions matching ids, author, and/or part (or all=true).",
        ),
        typed_tool_def::<WordxDiffParams>(
            "wordx_diff",
            "Compare two .docx files and emit word-level Track Changes redlines onto old_file base.",
        ),
        typed_tool_def::<WordxMergeParams>(
            "wordx_merge",
            "Concatenate one or more .docx documents onto a base .docx while remapping relationships, media, numbering, bookmarks, docPr IDs, footnotes/endnotes, and styles, split a .docx into standalone .docx chapters/sections/ranges (action='split'), or 3-way merge co-author Track Changes and comments (action='merge_feedback').",
        ),
        typed_tool_def::<WordxFootnoteParams>(
            "wordx_footnote",
            "List, add, delete, convert (footnote<->endnote), or configure numbering props (restart/num_fmt/num_start) on footnotes/endnotes.",
        ),
        typed_tool_def::<WordxCommentsResolveParams>(
            "wordx_comments_resolve",
            "Mark a comment resolved (or reopen=true) in word/commentsExtended.xml.",
        ),
        typed_tool_def::<WordxCommentsDeleteParams>(
            "wordx_comments_delete",
            "Selectively delete a comment by ID (optionally cascading to replies) across document/comments XML parts.",
        ),
        typed_tool_def::<WordxSanitizeParams>(
            "wordx_sanitize",
            "Inspect or strip identifying core.xml/app.xml metadata, anonymize authors, strip rsid attributes, prune unreferenced media/rels, fix duplicate wp:docPr IDs, strip hidden text runs (<w:vanish/>/<w:webHidden/>), clear <w:updateFields> & dirty field flags, and strip VBA macros, remote templates, or tracking/dangerous external links.",
        ),
        typed_tool_def::<WordxLinkParams>(
            "wordx_link",
            "List, add, update, or validate external hyperlinks against part .rels (word/_rels/document.xml.rels or header/footer/footnote/endnote .rels).",
        ),
        typed_tool_def::<WordxExportParams>(
            "wordx_export",
            "Export .docx to PDF, GFM Markdown (with optional media extraction, YAML frontmatter, comments, and section scoping), or render .docx/.pdf pages to PNG images.",
        ),
        typed_tool_def::<WordxCiteBibInitParams>(
            "wordx_cite_bib_init",
            "Insert an auto-updating Zotero bibliography field and sync custom document properties.",
        ),
        typed_tool_def::<WordxCiteEditParams>(
            "wordx_cite_edit",
            "Append, remove, or update per-item CSL attributes (locator/label/prefix/suffix/suppress_author/update_attrs) inside an existing Zotero CSL citation field, merge multiple/adjacent Zotero fields via merge_fields/merge_adjacent, repair fields/Track Changes hazards (action=repair), or conservatively relink plain-text citations to live Zotero fields (action=relink).",
        ),
        typed_tool_def::<WordxCiteSyncPreviewParams>(
            "wordx_cite_sync_preview",
            "Synchronize Zotero CSL preview text and optional ADDIN ZOTERO_BIBL preview (action=sync), sync embedded Zotero itemData from CSL-JSON and detach stale live DB URIs (action=sync_itemdata), switch journal citation style one-shot (action=switch_style, optional auto_fetch), repair broken Zotero fields and Track Changes hazards (action=repair), upgrade temporary markers to live Zotero fields (action=upgrade_temp), relink plain-text citations to live Zotero fields (action=relink), unformat EndNote fields (action=unformat_endnote), get/set ZOTERO_PREF_* preferences (action=prefs_get|prefs_set), list/search/inspect/install/fetch/remove CSL journal styles (action=styles_list|styles_search|styles_info|styles_install|styles_fetch|styles_remove), or import .bib/.ris/CSL-JSON files into Zotero Desktop (action=import).",
        ),
        typed_tool_def::<WordxListParams>(
            "wordx_list",
            "List numbered/bulleted paragraphs, insert multi-level Word lists (with num_id continuation or restart/start), or restart an existing paragraph range.",
        ),
        typed_tool_def::<WordxHeaderFooterParams>(
            "wordx_header_footer",
            "List, create/edit, or unlink per-section headers and footers (default/first/even) with PAGE/NUMPAGES/STYLEREF fields.",
        ),
        typed_tool_def::<WordxSdtParams>(
            "wordx_sdt",
            "Inspect or update Content Controls (<w:sdt>) while preserving <w:sdtPr> metadata (refuses locked/citation controls unless force=true).",
        ),
        typed_tool_def::<WordxBookmarkParams>(
            "wordx_bookmark",
            "List, add, or delete Word bookmarks (<w:bookmarkStart>/<w:bookmarkEnd>) in word/document.xml.",
        ),
        typed_tool_def::<WordxMetaParams>(
            "wordx_meta",
            "Read or update docProps/core.xml, docProps/app.xml, and non-Zotero docProps/custom.xml properties (preserving ZOTERO_PREF_*), import styles/theme from a reference .docx, inspect/set/clear Word document editing protection (<w:documentProtection>), or restore from the rolling session backup (*.backup_session.docx) via action='restore_backup'.",
        ),
        typed_tool_def::<WordxChartParams>(
            "wordx_chart",
            "List, inspect, or surgically update native DrawingML charts (chart*.xml cached series/categories/titles) and sync embedded .xlsx sheets.",
        ),
    ]
}
