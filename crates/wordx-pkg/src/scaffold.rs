use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::{PkgError, atomic};

const CONTENT_TYPES_TMPL: &str = include_str!("../templates/content_types.xml");
const ROOT_RELS_TMPL: &str = include_str!("../templates/root_rels.xml");
const DOC_RELS_TMPL: &str = include_str!("../templates/document_rels.xml");
const CORE_TMPL: &str = include_str!("../templates/core.xml");
const APP_TMPL: &str = include_str!("../templates/app.xml");
const STYLES_TMPL: &str = include_str!("../templates/styles.xml");
const DOC_SHELL_TMPL: &str = include_str!("../templates/document_shell.xml");

/// Supported document scaffold presets for `wordx new`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NewDocPreset {
    #[default]
    Blank,
    AcademicEn,
    AcademicZh,
    Nature,
    CoverLetter,
}

impl NewDocPreset {
    pub fn parse(raw: &str) -> Result<Self, PkgError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "blank" => Ok(Self::Blank),
            "academic-en" | "academic_en" | "academic" => Ok(Self::AcademicEn),
            "academic-zh" | "academic_zh" | "zh" | "cn" => Ok(Self::AcademicZh),
            "nature" => Ok(Self::Nature),
            "cover-letter" | "cover_letter" => Ok(Self::CoverLetter),
            other => Err(PkgError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "unknown preset '{other}' (expected blank|academic-en|academic-zh|nature|cover-letter)"
                ),
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blank => "blank",
            Self::AcademicEn => "academic-en",
            Self::AcademicZh => "academic-zh",
            Self::Nature => "nature",
            Self::CoverLetter => "cover-letter",
        }
    }
}

/// Supported page size presets for `wordx new`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PaperPreset {
    #[default]
    A4,
    Letter,
}

impl PaperPreset {
    pub fn parse(raw: &str) -> Result<Self, PkgError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "a4" => Ok(Self::A4),
            "letter" | "us-letter" => Ok(Self::Letter),
            other => Err(PkgError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("unknown paper size '{other}' (expected a4|letter)"),
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::A4 => "a4",
            Self::Letter => "letter",
        }
    }

    fn dimensions_twips(self) -> (u32, u32) {
        match self {
            Self::A4 => (11_906, 16_838),
            Self::Letter => (12_240, 15_840),
        }
    }
}

/// Options controlling `create_new_docx`.
#[derive(Debug, Clone, Default)]
pub struct NewDocOptions {
    pub preset: NewDocPreset,
    pub paper: PaperPreset,
    pub title: Option<String>,
    pub author: Option<String>,
    pub force: bool,
}

/// Core Dublin Core / OOXML document metadata fields for `docProps/core.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewDocCoreMetadata {
    pub title: Option<String>,
    pub creator: Option<String>,
    pub subject: Option<String>,
    pub description: Option<String>,
    pub keywords: Option<String>,
}

impl NewDocCoreMetadata {
    /// Returns `true` if all metadata fields are `None` or whitespace-only.
    pub fn is_empty(&self) -> bool {
        let blank = |v: &Option<String>| v.as_deref().is_none_or(|s| s.trim().is_empty());
        blank(&self.title)
            && blank(&self.creator)
            && blank(&self.subject)
            && blank(&self.description)
            && blank(&self.keywords)
    }
}

/// Extended scaffold options preserving [`NewDocOptions`] while adding core
/// metadata propagation and empty-body control (used by `--from-md`).
#[derive(Debug, Clone, Default)]
pub struct NewDocExtOptions {
    pub base: NewDocOptions,
    pub core: NewDocCoreMetadata,
    /// Omit the trailing blank `<w:p/>` placeholder on `Blank` scaffolds so
    /// Markdown-populated documents start and end without stray empty paragraphs.
    pub no_trailing_empty_para: bool,
}

/// Options controlling `instantiate_from_dotx`.
#[derive(Debug, Clone, Default)]
pub struct DotxInstantiateOpts {
    pub clear_body: bool,
    pub title: Option<String>,
    pub author: Option<String>,
}

/// Summary returned after scaffolding a new `.docx` package.
#[derive(Debug, Clone)]
pub struct NewDocReport {
    pub path: PathBuf,
    pub preset: String,
    pub paper: String,
    pub bytes_written: usize,
    pub sha256_after: String,
}

fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn build_text_run(text: &str, east_asia: Option<&str>) -> String {
    let preserve = if text.starts_with(char::is_whitespace) || text.ends_with(char::is_whitespace) {
        r#" xml:space="preserve""#
    } else {
        ""
    };
    let rpr = match east_asia {
        Some(ea) => format!(
            r#"<w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="{}" w:hAnsi="Times New Roman" w:cs="Times New Roman"/></w:rPr>"#,
            escape_xml(ea)
        ),
        None => String::new(),
    };
    format!(
        r#"<w:r>{rpr}<w:t{preserve}>{}</w:t></w:r>"#,
        escape_xml(text)
    )
}

fn build_para(style: Option<&str>, text: &str, east_asia: Option<&str>) -> String {
    let ppr = style
        .map(|st| format!(r#"<w:pPr><w:pStyle w:val="{}"/></w:pPr>"#, escape_xml(st)))
        .unwrap_or_default();
    if text.is_empty() && style.is_none() {
        "<w:p/>".to_string()
    } else {
        format!("<w:p>{ppr}{}</w:p>", build_text_run(text, east_asia))
    }
}

fn render_styles_xml(preset: NewDocPreset) -> String {
    let (east_asia, font_size, line_spacing, space_after) = match preset {
        NewDocPreset::Blank => ("SimSun", "22", "259", "160"),
        NewDocPreset::AcademicEn | NewDocPreset::Nature => ("SimSun", "24", "480", "0"),
        NewDocPreset::AcademicZh => ("宋体", "24", "360", "0"),
        NewDocPreset::CoverLetter => ("SimSun", "22", "276", "160"),
    };
    STYLES_TMPL
        .replace("__EAST_ASIA__", east_asia)
        .replace("__FONT_SIZE__", font_size)
        .replace("__LINE_SPACING__", line_spacing)
        .replace("__SPACE_AFTER__", space_after)
}

fn render_document_xml_with_opts(opts: &NewDocOptions, no_trailing_empty_para: bool) -> String {
    let (pg_w, pg_h) = opts.paper.dimensions_twips();
    let doc_grid = if opts.preset == NewDocPreset::AcademicZh {
        r#"<w:docGrid w:type="lines" w:linePitch="312"/>"#
    } else {
        ""
    };
    let sect_pr = format!(
        r#"<w:sectPr><w:pgSz w:w="{pg_w}" w:h="{pg_h}"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/><w:cols w:space="720"/>{doc_grid}</w:sectPr>"#
    );

    let title_opt = opts
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let author_opt = opts
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut body = String::new();
    match opts.preset {
        NewDocPreset::Blank => {
            if let Some(t) = title_opt {
                body.push_str(&build_para(Some("Title"), t, None));
            } else if !no_trailing_empty_para {
                body.push_str("<w:p/>");
            }
        }
        NewDocPreset::AcademicEn => {
            let title = title_opt.unwrap_or("Manuscript Title");
            body.push_str(&build_para(Some("Title"), title, None));
            if let Some(a) = author_opt {
                body.push_str(&build_para(None, a, None));
            }
            body.push_str(&build_para(Some("Heading1"), "Abstract", None));
            body.push_str(&build_para(
                None,
                "Concise summary of background, methods, key results, and implications.",
                None,
            ));
            for heading in [
                "1. Introduction",
                "2. Methods",
                "3. Results",
                "4. Discussion",
                "References",
            ] {
                body.push_str(&build_para(Some("Heading1"), heading, None));
                body.push_str("<w:p/>");
            }
        }
        NewDocPreset::AcademicZh => {
            let ea = Some("宋体");
            let title = title_opt.unwrap_or("学术论文标题");
            body.push_str(&build_para(Some("Title"), title, ea));
            if let Some(a) = author_opt {
                body.push_str(&build_para(None, a, ea));
            }
            let sections = [
                ("摘要", "请在此处撰写中文摘要内容。"),
                ("1. 引言", "请在此处阐述研究背景、现状与科学问题。"),
                ("2. 数据与方法", "请在此处说明研究数据来源与分析方法。"),
                ("3. 结果与分析", "请在此处呈现主要研究结果与机制分析。"),
                ("4. 结论与讨论", "请在此处总结核心结论并讨论未来展望。"),
                ("参考文献", "请在此处插入或列出参考文献。"),
            ];
            for (h, placeholder) in sections {
                body.push_str(&build_para(Some("Heading1"), h, ea));
                body.push_str(&build_para(None, placeholder, ea));
            }
        }
        NewDocPreset::Nature => {
            let title = title_opt.unwrap_or("Title of the Manuscript");
            body.push_str(&build_para(Some("Title"), title, None));
            if let Some(a) = author_opt {
                body.push_str(&build_para(None, a, None));
            }
            body.push_str(&build_para(Some("Heading1"), "Abstract", None));
            body.push_str(&build_para(
                None,
                "Summary paragraph referencing main findings in 150–200 words.",
                None,
            ));
            for heading in ["Main", "Methods", "References", "Figure legends"] {
                body.push_str(&build_para(Some("Heading1"), heading, None));
                body.push_str("<w:p/>");
            }
        }
        NewDocPreset::CoverLetter => {
            let title = title_opt.unwrap_or("Untitled Manuscript");
            let sign_off = author_opt.unwrap_or("The Authors");
            body.push_str(&build_para(None, "Dear Editor,", None));
            body.push_str(&build_para(
                None,
                &format!(
                    "Please find enclosed our manuscript entitled \"{title}\" for consideration for publication."
                ),
                None,
            ));
            body.push_str(&build_para(
                None,
                "We confirm that this manuscript is original, has not been published elsewhere, and is not under consideration by another journal. All authors have approved the submission and declare no competing interests.",
                None,
            ));
            body.push_str(&build_para(None, "Sincerely,", None));
            body.push_str(&build_para(None, sign_off, None));
        }
    }

    DOC_SHELL_TMPL
        .replace("__BODY__", &body)
        .replace("__SECT_PR__", &sect_pr)
}

fn non_empty_opt(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// Applies non-empty fields from [`NewDocCoreMetadata`] onto an existing `docProps/core.xml`
/// string without altering unrelated elements or namespaces.
pub fn apply_core_metadata_to_xml(core_xml: &str, core: &NewDocCoreMetadata) -> String {
    let mut updated = core_xml.to_string();
    if let Some(title) = non_empty_opt(&core.title) {
        updated = upsert_core_elem(&updated, "dc:title", title);
    }
    if let Some(creator) = non_empty_opt(&core.creator) {
        updated = upsert_core_elem(&updated, "dc:creator", creator);
        updated = upsert_core_elem(&updated, "cp:lastModifiedBy", creator);
    }
    if let Some(subject) = non_empty_opt(&core.subject) {
        updated = upsert_core_elem(&updated, "dc:subject", subject);
    }
    if let Some(description) = non_empty_opt(&core.description) {
        updated = upsert_core_elem(&updated, "dc:description", description);
    }
    if let Some(keywords) = non_empty_opt(&core.keywords) {
        updated = upsert_core_elem(&updated, "cp:keywords", keywords);
    }
    updated
}

/// Propagates [`NewDocCoreMetadata`] into `docProps/core.xml` inside an open [`crate::DocxPackage`],
/// creating `docProps/core.xml` (and registering its `[Content_Types].xml` override and
/// `_rels/.rels` relationship) if missing.
pub fn apply_core_metadata_to_pkg(
    pkg: &mut crate::DocxPackage,
    core: &NewDocCoreMetadata,
) -> Result<(), PkgError> {
    if core.is_empty() {
        return Ok(());
    }
    if pkg.has_part("docProps/core.xml") {
        let existing = pkg.read_part_string("docProps/core.xml")?;
        let updated = apply_core_metadata_to_xml(&existing, core);
        if updated != existing {
            pkg.set_part_string("docProps/core.xml", &updated);
        }
        return Ok(());
    }

    let base_core = CORE_TMPL.replace("__TITLE__", "").replace("__AUTHOR__", "");
    let updated_core = apply_core_metadata_to_xml(&base_core, core);
    pkg.set_part_string("docProps/core.xml", &updated_core);

    if pkg.has_part("[Content_Types].xml") {
        let ct = pkg.read_part_string("[Content_Types].xml")?;
        if !ct.contains("/docProps/core.xml") {
            let updated_ct = ct.replace(
                "</Types>",
                r#"  <Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/></Types>"#,
            );
            pkg.set_part_string("[Content_Types].xml", &updated_ct);
        }
    }
    if pkg.has_part("_rels/.rels") {
        let rels = pkg.read_part_string("_rels/.rels")?;
        if !rels.contains("docProps/core.xml") {
            let updated_rels = rels.replace(
                "</Relationships>",
                r#"  <Relationship Id="rIdCore" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/></Relationships>"#,
            );
            pkg.set_part_string("_rels/.rels", &updated_rels);
        }
    }
    Ok(())
}

/// Trims a trailing empty placeholder paragraph (`<w:p/>` or `<w:p></w:p>`) immediately
/// preceding `<w:sectPr` or `</w:body>` when preceded by at least one block element.
pub fn trim_trailing_empty_para_xml(doc_xml: &str) -> String {
    let Some(body_open) = doc_xml.find("<w:body>") else {
        return doc_xml.to_string();
    };
    let body_start = body_open + "<w:body>".len();
    let Some(body_end) = doc_xml.rfind("</w:body>") else {
        return doc_xml.to_string();
    };
    if body_end <= body_start {
        return doc_xml.to_string();
    }
    let body = &doc_xml[body_start..body_end];
    let Ok(Some(cut_abs)) = wordx_span::find_body_end_insert_offset(doc_xml) else {
        return doc_xml.to_string();
    };
    if cut_abs < body_start || cut_abs > body_end {
        return doc_xml.to_string();
    }
    let cut_rel = cut_abs - body_start;
    let before_sect = &body[..cut_rel];
    let trimmed = before_sect.trim_end();
    let suffix_len = trimmed
        .strip_suffix("<w:p/>")
        .or_else(|| trimmed.strip_suffix("<w:p></w:p>"))
        .map(|prefix| prefix.trim_end().len());
    let Some(prefix_len) = suffix_len else {
        return doc_xml.to_string();
    };
    let prefix = &trimmed[..prefix_len];
    if !prefix.contains("<w:p") && !prefix.contains("<w:tbl") {
        return doc_xml.to_string();
    }
    let mut out = String::with_capacity(doc_xml.len());
    out.push_str(&doc_xml[..body_start]);
    out.push_str(prefix);
    out.push_str(&body[cut_rel..]);
    out.push_str(&doc_xml[body_end..]);
    out
}

/// Renders a minimal, valid OOXML `.docx` package into raw ZIP bytes.
pub fn build_scaffold_bytes(opts: &NewDocOptions) -> Result<Vec<u8>, PkgError> {
    build_scaffold_bytes_with_core(opts, &NewDocCoreMetadata::default(), false)
}

/// Renders a minimal, valid OOXML `.docx` package with extended [`NewDocCoreMetadata`]
/// propagated into `docProps/core.xml` and optional suppression of the blank scaffold
/// `<w:p/>` placeholder (`no_trailing_empty_para`).
pub fn build_scaffold_bytes_with_core(
    opts: &NewDocOptions,
    core: &NewDocCoreMetadata,
    no_trailing_empty_para: bool,
) -> Result<Vec<u8>, PkgError> {
    let title_esc = core
        .title
        .as_deref()
        .or(opts.title.as_deref())
        .map(|s| escape_xml(s.trim()))
        .unwrap_or_default();
    let author_esc = core
        .creator
        .as_deref()
        .or(opts.author.as_deref())
        .map(|s| escape_xml(s.trim()))
        .unwrap_or_default();
    let mut core_xml = CORE_TMPL
        .replace("__TITLE__", &title_esc)
        .replace("__AUTHOR__", &author_esc);
    if let Some(subject) = core
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        core_xml = upsert_core_elem(&core_xml, "dc:subject", subject);
    }
    if let Some(desc) = core
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        core_xml = upsert_core_elem(&core_xml, "dc:description", desc);
    }
    if let Some(kw) = core
        .keywords
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        core_xml = upsert_core_elem(&core_xml, "cp:keywords", kw);
    }

    let styles_xml = render_styles_xml(opts.preset);
    let doc_xml = render_document_xml_with_opts(opts, no_trailing_empty_para);

    let mut buf = Cursor::new(Vec::new());
    {
        // Scaffold builder assembling a fresh .docx ZIP package in memory.
        #[allow(clippy::disallowed_methods)]
        let mut writer = ZipWriter::new(&mut buf);
        let zopts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let entries: [(&str, &[u8]); 7] = [
            ("[Content_Types].xml", CONTENT_TYPES_TMPL.as_bytes()),
            ("_rels/.rels", ROOT_RELS_TMPL.as_bytes()),
            ("docProps/core.xml", core_xml.as_bytes()),
            ("docProps/app.xml", APP_TMPL.as_bytes()),
            ("word/_rels/document.xml.rels", DOC_RELS_TMPL.as_bytes()),
            ("word/styles.xml", styles_xml.as_bytes()),
            ("word/document.xml", doc_xml.as_bytes()),
        ];
        for (name, data) in entries {
            writer.start_file(name, zopts)?;
            writer.write_all(data)?;
        }
        writer.finish()?;
    }
    Ok(buf.into_inner())
}

/// Renders a `.docx` scaffold package using [`NewDocExtOptions`].
pub fn build_scaffold_bytes_with_ext_opts(opts: &NewDocExtOptions) -> Result<Vec<u8>, PkgError> {
    build_scaffold_bytes_with_core(&opts.base, &opts.core, opts.no_trailing_empty_para)
}

/// Atomically scaffolds a new `.docx` file at `dest` (refusing to overwrite unless `opts.force`).
pub fn create_new_docx(dest: &Path, opts: &NewDocOptions) -> Result<NewDocReport, PkgError> {
    create_new_docx_with_ext_opts(
        dest,
        &NewDocExtOptions {
            base: opts.clone(),
            core: NewDocCoreMetadata::default(),
            no_trailing_empty_para: false,
        },
    )
}

/// Atomically scaffolds a new `.docx` file at `dest` using [`NewDocExtOptions`].
pub fn create_new_docx_with_ext_opts(
    dest: &Path,
    opts: &NewDocExtOptions,
) -> Result<NewDocReport, PkgError> {
    if dest.exists() && !opts.base.force {
        return Err(PkgError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "destination '{}' already exists (pass --force to overwrite)",
                dest.display()
            ),
        )));
    }
    let bytes = build_scaffold_bytes_with_ext_opts(opts)?;
    let sha256_after = crate::sha256_bytes_hex(&bytes);
    atomic::write_bytes_atomic(dest, &bytes, true)?;
    Ok(NewDocReport {
        path: dest.to_path_buf(),
        preset: opts.base.preset.as_str().to_string(),
        paper: opts.base.paper.as_str().to_string(),
        bytes_written: bytes.len(),
        sha256_after,
    })
}

fn find_tag_close(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn extract_attr_value(tag_slice: &str, attr_name: &str) -> Option<String> {
    let pos = tag_slice.find(attr_name)?;
    let rest = &tag_slice[pos + attr_name.len()..];
    let after_eq = rest.trim_start().strip_prefix('=')?.trim_start();
    let quote = after_eq.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let inner = &after_eq[1..];
    let end = inner.find(quote)?;
    Some(inner[..end].to_string())
}

fn strip_element_by_name(xml: &str, tag_name: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(xml.len());
    let mut rids = Vec::new();
    let open_prefix = format!("<{tag_name}");
    let close_tag = format!("</{tag_name}>");
    let mut cursor = 0usize;

    while let Some(rel) = xml[cursor..].find(&open_prefix) {
        let start = cursor + rel;
        let after_name = start + open_prefix.len();
        let next_b = xml.as_bytes().get(after_name).copied();
        if !matches!(next_b, Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')) {
            out.push_str(&xml[cursor..after_name]);
            cursor = after_name;
            continue;
        }
        let Some(tag_end) = find_tag_close(xml.as_bytes(), start) else {
            break;
        };
        out.push_str(&xml[cursor..start]);
        let open_slice = &xml[start..tag_end];
        if let Some(rid) = extract_attr_value(open_slice, "r:id") {
            rids.push(rid);
        }
        if open_slice.trim_end().ends_with("/>") {
            cursor = tag_end;
        } else if let Some(rel_close) = xml[tag_end..].find(&close_tag) {
            cursor = tag_end + rel_close + close_tag.len();
        } else {
            cursor = tag_end;
        }
    }
    out.push_str(&xml[cursor..]);
    (out, rids)
}

fn strip_attached_template_rels(rels_xml: &str, removed_rids: &[String]) -> String {
    let mut out = String::with_capacity(rels_xml.len());
    let mut cursor = 0usize;
    while let Some(rel) = rels_xml[cursor..].find("<Relationship") {
        let start = cursor + rel;
        let after_name = start + "<Relationship".len();
        let next_b = rels_xml.as_bytes().get(after_name).copied();
        if !matches!(next_b, Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')) {
            out.push_str(&rels_xml[cursor..after_name]);
            cursor = after_name;
            continue;
        }
        let Some(tag_end) = find_tag_close(rels_xml.as_bytes(), start) else {
            break;
        };
        let end = if rels_xml[start..tag_end].trim_end().ends_with("/>") {
            tag_end
        } else if let Some(rel_close) = rels_xml[tag_end..].find("</Relationship>") {
            tag_end + rel_close + "</Relationship>".len()
        } else {
            tag_end
        };
        let tag_slice = &rels_xml[start..tag_end];
        let is_attached_type =
            extract_attr_value(tag_slice, "Type").is_some_and(|t| t.ends_with("/attachedTemplate"));
        let is_removed_id = extract_attr_value(tag_slice, "Id")
            .is_some_and(|id| removed_rids.iter().any(|r| r == &id));
        out.push_str(&rels_xml[cursor..start]);
        if !is_attached_type && !is_removed_id {
            out.push_str(&rels_xml[start..end]);
        }
        cursor = end;
    }
    out.push_str(&rels_xml[cursor..]);
    out
}

fn clear_body_preserving_root_and_sectpr(doc_xml: &str) -> Result<String, PkgError> {
    let bytes = doc_xml.as_bytes();
    let mut search_from = 0usize;
    let mut body_open_end = None;
    while let Some(rel) = doc_xml[search_from..].find("<w:body") {
        let pos = search_from + rel;
        let next_b = bytes.get(pos + "<w:body".len()).copied();
        if matches!(next_b, Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')) {
            let end = find_tag_close(bytes, pos).ok_or_else(|| {
                PkgError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "malformed <w:body> opening tag in template word/document.xml",
                ))
            })?;
            if doc_xml[pos..end].trim_end().ends_with("/>") {
                return Ok(doc_xml.replacen(&doc_xml[pos..end], "<w:body><w:p/></w:body>", 1));
            }
            body_open_end = Some(end);
            break;
        }
        search_from = pos + 7;
    }
    let body_start = body_open_end.ok_or_else(|| {
        PkgError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "template word/document.xml is missing <w:body>",
        ))
    })?;
    let body_end = doc_xml.rfind("</w:body>").ok_or_else(|| {
        PkgError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "template word/document.xml is missing </w:body>",
        ))
    })?;
    if body_end < body_start {
        return Err(PkgError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "template word/document.xml has inverted <w:body> bounds",
        )));
    }

    let inner = &doc_xml[body_start..body_end];
    let ibytes = inner.as_bytes();
    let mut pos = 0usize;
    let mut depth = 0usize;
    let mut last_sect_start: Option<usize> = None;
    let mut last_sect_pr: Option<&str> = None;

    while pos < ibytes.len() {
        let Some(rel_lt) = inner[pos..].find('<') else {
            break;
        };
        let tag_start = pos + rel_lt;
        let rest = &inner[tag_start..];
        if rest.starts_with("<!--") {
            if let Some(end_c) = rest.find("-->") {
                pos = tag_start + end_c + 3;
                continue;
            }
            break;
        }
        if rest.starts_with("<![CDATA[") {
            if let Some(end_cd) = rest.find("]]>") {
                pos = tag_start + end_cd + 3;
                continue;
            }
            break;
        }
        if rest.starts_with("<?") {
            if let Some(end_pi) = rest.find("?>") {
                pos = tag_start + end_pi + 2;
                continue;
            }
            break;
        }
        let Some(tag_end) = find_tag_close(ibytes, tag_start) else {
            break;
        };
        let tag = &inner[tag_start..tag_end];
        if tag.starts_with("</") {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                if let Some(sect_s) = last_sect_start.take() {
                    if tag == "</w:sectPr>" {
                        last_sect_pr = Some(&inner[sect_s..tag_end]);
                    }
                }
            }
        } else if tag.trim_end().ends_with("/>") {
            if depth == 0
                && tag.starts_with("<w:sectPr")
                && matches!(
                    tag.as_bytes().get("<w:sectPr".len()).copied(),
                    Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')
                )
            {
                last_sect_pr = Some(tag);
            }
        } else {
            if depth == 0
                && tag.starts_with("<w:sectPr")
                && matches!(
                    tag.as_bytes().get("<w:sectPr".len()).copied(),
                    Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')
                )
            {
                last_sect_start = Some(tag_start);
            }
            depth += 1;
        }
        pos = tag_end;
    }

    let mut out = String::with_capacity(doc_xml.len());
    out.push_str(&doc_xml[..body_start]);
    out.push_str("<w:p/>");
    if let Some(sect) = last_sect_pr {
        out.push_str(sect);
    }
    out.push_str(&doc_xml[body_end..]);
    Ok(out)
}

fn upsert_core_elem(core_xml: &str, tag: &str, value: &str) -> String {
    let escaped = escape_xml(value.trim());
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    if let Some(start) = core_xml.find(&open) {
        let next_b = core_xml.as_bytes().get(start + open.len()).copied();
        if matches!(next_b, Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')) {
            if let Some(tag_end) = find_tag_close(core_xml.as_bytes(), start) {
                if core_xml[start..tag_end].trim_end().ends_with("/>") {
                    let mut out = String::with_capacity(core_xml.len() + escaped.len());
                    out.push_str(&core_xml[..start]);
                    out.push_str(&format!("<{tag}>{escaped}</{tag}>"));
                    out.push_str(&core_xml[tag_end..]);
                    return out;
                }
                if let Some(rel_close) = core_xml[tag_end..].find(&close) {
                    let close_end = tag_end + rel_close + close.len();
                    let mut out = String::with_capacity(core_xml.len() + escaped.len());
                    out.push_str(&core_xml[..start]);
                    out.push_str(&format!("<{tag}>{escaped}</{tag}>"));
                    out.push_str(&core_xml[close_end..]);
                    return out;
                }
            }
        }
    }
    if let Some(close_root) = core_xml.rfind("</cp:coreProperties>") {
        let mut out = String::with_capacity(core_xml.len() + escaped.len() + 32);
        out.push_str(&core_xml[..close_root]);
        out.push_str(&format!("  <{tag}>{escaped}</{tag}>\n"));
        out.push_str(&core_xml[close_root..]);
        return out;
    }
    core_xml.to_string()
}

fn detect_paper_from_doc_xml(doc_xml: &str) -> String {
    if let Some(pos) = doc_xml.find("<w:pgSz") {
        if let Some(end) = find_tag_close(doc_xml.as_bytes(), pos) {
            if let Some(w) = extract_attr_value(&doc_xml[pos..end], "w:w") {
                if w == "12240" {
                    return "letter".to_string();
                }
                if w == "11906" {
                    return "a4".to_string();
                }
            }
        }
    }
    "template".to_string()
}

/// Instantiates a standalone `.docx` document from a `.dotx` Word template.
///
/// Rewrites `[Content_Types].xml` template content types (`template.main+xml` -> `document.main+xml`),
/// strips `<w:attachedTemplate>` from `word/settings.xml` and `word/_rels/settings.xml.rels`,
/// optionally clears body blocks while keeping `<w:sectPr>` and styles/themes/headers intact,
/// and rejects macro-enabled `.dotm` / `vbaProject.bin` templates.
pub fn instantiate_from_dotx(
    dotx_path: &Path,
    out_path: &Path,
    opts: &DotxInstantiateOpts,
) -> Result<NewDocReport, PkgError> {
    if dotx_path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dotm"))
    {
        return Err(PkgError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "macro-enabled .dotm template '{}' is not supported; save as macro-free .dotx first",
                dotx_path.display()
            ),
        )));
    }

    let mut pkg = crate::DocxPackage::open(dotx_path)?;
    for part in pkg.part_names() {
        let lower = part.to_ascii_lowercase();
        if lower.contains("vbaproject") || lower.contains("/activex") || lower.contains("vbadata") {
            return Err(PkgError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "template '{}' contains macro/ActiveX part '{part}'; convert to macro-free .dotx first",
                    dotx_path.display()
                ),
            )));
        }
    }

    if !pkg.has_part("word/document.xml") {
        return Err(PkgError::MissingPart("word/document.xml".to_string()));
    }

    if pkg.has_part("[Content_Types].xml") {
        let ct = pkg.read_part_string("[Content_Types].xml")?;
        let mut updated_ct = ct
            .replace(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
            )
            .replace(
                "application/vnd.ms-word.template.macroEnabledTemplate.main+xml",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
            )
            .replace(
                "application/vnd.ms-word.document.macroEnabled.main+xml",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
            )
            .replace(
                "application/vnd.ms-word.template.macroEnabled.12",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
            );
        if (opts.title.is_some() || opts.author.is_some())
            && !pkg.has_part("docProps/core.xml")
            && !updated_ct.contains("/docProps/core.xml")
        {
            updated_ct = updated_ct.replace(
                "</Types>",
                r#"  <Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/></Types>"#,
            );
        }
        if updated_ct != ct {
            pkg.set_part_string("[Content_Types].xml", &updated_ct);
        }
    }

    if pkg.has_part("word/settings.xml") {
        let settings_xml = pkg.read_part_string("word/settings.xml")?;
        let (cleaned_settings, removed_rids) =
            strip_element_by_name(&settings_xml, "w:attachedTemplate");
        if cleaned_settings != settings_xml {
            pkg.set_part_string("word/settings.xml", &cleaned_settings);
        }
        if pkg.has_part("word/_rels/settings.xml.rels") {
            let s_rels = pkg.read_part_string("word/_rels/settings.xml.rels")?;
            let cleaned_rels = strip_attached_template_rels(&s_rels, &removed_rids);
            if cleaned_rels != s_rels {
                pkg.set_part_string("word/_rels/settings.xml.rels", &cleaned_rels);
            }
        }
    }

    let doc_xml = pkg.read_part_string("word/document.xml")?;
    let paper = detect_paper_from_doc_xml(&doc_xml);
    if opts.clear_body {
        let cleared_doc = clear_body_preserving_root_and_sectpr(&doc_xml)?;
        pkg.set_part_string("word/document.xml", &cleared_doc);
    }

    if opts.title.is_some() || opts.author.is_some() {
        if pkg.has_part("docProps/core.xml") {
            let mut core_xml = pkg.read_part_string("docProps/core.xml")?;
            if let Some(ref title) = opts.title {
                core_xml = upsert_core_elem(&core_xml, "dc:title", title);
            }
            if let Some(ref author) = opts.author {
                core_xml = upsert_core_elem(&core_xml, "dc:creator", author);
                core_xml = upsert_core_elem(&core_xml, "cp:lastModifiedBy", author);
            }
            pkg.set_part_string("docProps/core.xml", &core_xml);
        } else {
            let title_esc = opts
                .title
                .as_deref()
                .map(|s| escape_xml(s.trim()))
                .unwrap_or_default();
            let author_esc = opts
                .author
                .as_deref()
                .map(|s| escape_xml(s.trim()))
                .unwrap_or_default();
            let core_xml = CORE_TMPL
                .replace("__TITLE__", &title_esc)
                .replace("__AUTHOR__", &author_esc);
            pkg.set_part_string("docProps/core.xml", &core_xml);
            if pkg.has_part("_rels/.rels") {
                let rels = pkg.read_part_string("_rels/.rels")?;
                if !rels.contains("docProps/core.xml") {
                    let updated_rels = rels.replace(
                        "</Relationships>",
                        r#"  <Relationship Id="rIdCore" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/></Relationships>"#,
                    );
                    pkg.set_part_string("_rels/.rels", &updated_rels);
                }
            }
        }
    }

    let save_rep = pkg.save_atomic(
        out_path,
        crate::SaveOptions {
            session_backup: false,
            strip_quarantine: true,
            expected_sha256: None,
        },
    )?;

    Ok(NewDocReport {
        path: out_path.to_path_buf(),
        preset: "dotx".to_string(),
        paper,
        bytes_written: save_rep.bytes_written,
        sha256_after: save_rep.sha256_after,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DocxPackage;
    use std::fs;

    #[test]
    fn creates_all_presets_with_paper_sizes_and_force_overwrite_guard() {
        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_new_test");
        let dir = _dir_guard.path().to_path_buf();

        let presets = [
            NewDocPreset::Blank,
            NewDocPreset::AcademicEn,
            NewDocPreset::AcademicZh,
            NewDocPreset::Nature,
            NewDocPreset::CoverLetter,
        ];

        for (i, preset) in presets.iter().enumerate() {
            let paper = if i % 2 == 0 {
                PaperPreset::A4
            } else {
                PaperPreset::Letter
            };
            let out = dir.join(format!("{}.docx", preset.as_str()));
            let rep = create_new_docx(
                &out,
                &NewDocOptions {
                    preset: *preset,
                    paper,
                    title: Some("Climate & Aerosol <Test>".to_string()),
                    author: Some("Jane & Doe".to_string()),
                    force: false,
                },
            )
            .unwrap();
            assert_eq!(rep.preset, preset.as_str());
            assert_eq!(rep.paper, paper.as_str());
            assert!(rep.bytes_written > 0);

            let pkg = DocxPackage::open(&out).unwrap();
            for req in [
                "[Content_Types].xml",
                "_rels/.rels",
                "docProps/core.xml",
                "docProps/app.xml",
                "word/_rels/document.xml.rels",
                "word/styles.xml",
                "word/document.xml",
            ] {
                assert!(pkg.has_part(req), "missing {req} for {}", preset.as_str());
            }

            let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
            let core_xml = pkg.read_part_string("docProps/core.xml").unwrap();
            assert!(core_xml.contains("Climate &amp; Aerosol &lt;Test&gt;"));
            assert!(core_xml.contains("Jane &amp; Doe"));
            match paper {
                PaperPreset::A4 => assert!(doc_xml.contains(r#"w:w="11906" w:h="16838""#)),
                PaperPreset::Letter => assert!(doc_xml.contains(r#"w:w="12240" w:h="15840""#)),
            }
            if *preset == NewDocPreset::AcademicZh {
                assert!(doc_xml.contains(r#"<w:docGrid w:type="lines" w:linePitch="312"/>"#));
                assert!(doc_xml.contains(r#"w:eastAsia="宋体""#));
            }
        }

        // Refuses overwrite unless force=true; leaves zero temp clutter.
        let existing = dir.join("blank.docx");
        let err = create_new_docx(
            &existing,
            &NewDocOptions {
                preset: NewDocPreset::Blank,
                paper: PaperPreset::A4,
                title: None,
                author: None,
                force: false,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("already exists"));

        create_new_docx(
            &existing,
            &NewDocOptions {
                preset: NewDocPreset::Nature,
                paper: PaperPreset::Letter,
                title: Some("Overwritten".to_string()),
                author: None,
                force: true,
            },
        )
        .unwrap();
        let pkg2 = DocxPackage::open(&existing).unwrap();
        assert!(
            pkg2.read_part_string("word/document.xml")
                .unwrap()
                .contains("Overwritten")
        );

        // Verify no leftover .tmp or .backup_session files in dir.
        for entry in fs::read_dir(&dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !name.contains(".wordx.tmp") && !name.contains("backup_session"),
                "unexpected clutter file: {name}"
            );
        }
    }

    #[test]
    fn instantiates_dotx_rewrites_content_type_strips_attached_template_clears_body_and_rejects_macros()
     {
        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_dotx_test");
        let dir = _dir_guard.path().to_path_buf();

        let dotx_path = dir.join("journal.dotx");
        let base_bytes = build_scaffold_bytes(&NewDocOptions {
            preset: NewDocPreset::Nature,
            paper: PaperPreset::Letter,
            title: Some("Template Title".to_string()),
            author: Some("Template Author".to_string()),
            force: true,
        })
        .unwrap();
        let mut tpkg = crate::DocxPackage::from_bytes(base_bytes).unwrap();
        let ct = tpkg
            .read_part_string("[Content_Types].xml")
            .unwrap()
            .replace(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml",
            );
        tpkg.set_part_string("[Content_Types].xml", &ct);
        tpkg.set_part_string(
            "word/settings.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:attachedTemplate r:id="rId9"/><w:defaultTabStop w:val="720"/></w:settings>"#,
        );
        tpkg.set_part_string(
            "word/_rels/settings.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId9" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/attachedTemplate" Target="file:///tmpl.dotx" TargetMode="External"/><Relationship Id="rId10" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXml" Target="../customXml/item1.xml"/></Relationships>"#,
        );
        tpkg.set_part_string(
            "word/header1.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Journal Header</w:t></w:r></w:p></w:hdr>"#,
        );
        tpkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r><w:t>Placeholder Template Paragraph</w:t></w:r></w:p>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:sectPr><w:headerReference w:type="default" r:id="rId5"/><w:pgSz w:w="12240" w:h="15840"/></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        tpkg.save_atomic(&dotx_path, crate::SaveOptions::default())
            .unwrap();

        // 1. Keep body (clear_body=false)
        let keep_out = dir.join("from_template_keep.docx");
        let keep_rep = instantiate_from_dotx(
            &dotx_path,
            &keep_out,
            &DotxInstantiateOpts {
                clear_body: false,
                title: Some("My Paper".to_string()),
                author: Some("Alice".to_string()),
            },
        )
        .unwrap();
        assert_eq!(keep_rep.preset, "dotx");
        assert_eq!(keep_rep.paper, "letter");

        let keep_pkg = crate::DocxPackage::open(&keep_out).unwrap();
        let keep_ct = keep_pkg.read_part_string("[Content_Types].xml").unwrap();
        assert!(!keep_ct.contains("template.main+xml"));
        assert!(keep_ct.contains("document.main+xml"));
        assert!(
            !keep_pkg
                .read_part_string("word/settings.xml")
                .unwrap()
                .contains("attachedTemplate")
        );
        assert!(
            keep_pkg
                .read_part_string("word/settings.xml")
                .unwrap()
                .contains("defaultTabStop")
        );
        let keep_srels = keep_pkg
            .read_part_string("word/_rels/settings.xml.rels")
            .unwrap();
        assert!(!keep_srels.contains("attachedTemplate"));
        assert!(keep_srels.contains("rId10"));
        assert!(
            keep_pkg
                .read_part_string("word/document.xml")
                .unwrap()
                .contains("Placeholder Template Paragraph")
        );
        assert!(
            keep_pkg
                .read_part_string("docProps/core.xml")
                .unwrap()
                .contains("My Paper")
        );
        assert!(
            keep_pkg
                .read_part_string("docProps/core.xml")
                .unwrap()
                .contains("Alice")
        );
        assert!(keep_pkg.has_part("word/header1.xml"));

        // 2. Clear body (clear_body=true) while preserving <w:sectPr> and header/styles
        let cleared_out = dir.join("from_template_cleared.docx");
        instantiate_from_dotx(
            &dotx_path,
            &cleared_out,
            &DotxInstantiateOpts {
                clear_body: true,
                title: None,
                author: None,
            },
        )
        .unwrap();
        let cleared_pkg = crate::DocxPackage::open(&cleared_out).unwrap();
        let cleared_doc = cleared_pkg.read_part_string("word/document.xml").unwrap();
        assert!(!cleared_doc.contains("Placeholder Template Paragraph"));
        assert!(!cleared_doc.contains("<w:tbl>"));
        assert!(cleared_doc.contains("<w:p/><w:sectPr><w:headerReference w:type=\"default\" r:id=\"rId5\"/><w:pgSz w:w=\"12240\" w:h=\"15840\"/></w:sectPr>"));
        assert!(cleared_pkg.has_part("word/styles.xml"));
        assert!(cleared_pkg.has_part("word/header1.xml"));

        // 3. Reject .dotm and embedded vbaProject.bin
        let dotm_path = dir.join("macro.dotm");
        fs::copy(&dotx_path, &dotm_path).unwrap();
        let err_dotm = instantiate_from_dotx(
            &dotm_path,
            &dir.join("bad1.docx"),
            &DotxInstantiateOpts::default(),
        )
        .unwrap_err();
        assert!(err_dotm.to_string().contains(".dotm"));

        let mut vba_pkg = crate::DocxPackage::open(&dotx_path).unwrap();
        vba_pkg.set_part_bytes("word/vbaProject.bin", vec![1, 2, 3]);
        let vba_dotx = dir.join("with_vba.dotx");
        vba_pkg
            .save_atomic(&vba_dotx, crate::SaveOptions::default())
            .unwrap();
        let err_vba = instantiate_from_dotx(
            &vba_dotx,
            &dir.join("bad2.docx"),
            &DotxInstantiateOpts::default(),
        )
        .unwrap_err();
        assert!(err_vba.to_string().contains("vbaProject"));
    }

    #[test]
    fn scaffold_with_core_metadata_no_trailing_empty_para_and_new_styles() {
        let core = NewDocCoreMetadata {
            title: Some("Synthetic Title & Notes".to_string()),
            creator: Some("Alice Researcher".to_string()),
            subject: Some("Atmospheric Physics".to_string()),
            description: Some("Summary <abstract>".to_string()),
            keywords: Some("climate, dynamics".to_string()),
        };
        let bytes = build_scaffold_bytes_with_core(&NewDocOptions::default(), &core, true).unwrap();
        let mut pkg = DocxPackage::from_bytes(bytes).unwrap();

        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        assert!(!doc_xml.contains("<w:p/>"));
        assert!(doc_xml.contains("<w:body><w:sectPr>"));

        let core_xml = pkg.read_part_string("docProps/core.xml").unwrap();
        assert!(core_xml.contains("<dc:title>Synthetic Title &amp; Notes</dc:title>"));
        assert!(core_xml.contains("<dc:creator>Alice Researcher</dc:creator>"));
        assert!(core_xml.contains("<cp:lastModifiedBy>Alice Researcher</cp:lastModifiedBy>"));
        assert!(core_xml.contains("<dc:subject>Atmospheric Physics</dc:subject>"));
        assert!(core_xml.contains("<dc:description>Summary &lt;abstract&gt;</dc:description>"));
        assert!(core_xml.contains("<cp:keywords>climate, dynamics</cp:keywords>"));

        let styles_xml = pkg.read_part_string("word/styles.xml").unwrap();
        for sid in [
            "Heading4", "Heading5", "Heading6", "Quote", "Code", "CodeChar",
        ] {
            assert!(
                styles_xml.contains(&format!(r#"w:styleId="{sid}""#)),
                "missing style {sid}"
            );
        }

        // Verify apply_core_metadata_to_pkg creates core.xml cleanly when missing
        pkg.remove_part("docProps/core.xml");
        assert!(!pkg.has_part("docProps/core.xml"));
        apply_core_metadata_to_pkg(&mut pkg, &core).unwrap();
        assert!(pkg.has_part("docProps/core.xml"));
        let rebuilt_core = pkg.read_part_string("docProps/core.xml").unwrap();
        assert!(rebuilt_core.contains("<dc:subject>Atmospheric Physics</dc:subject>"));
        assert!(rebuilt_core.contains("<cp:keywords>climate, dynamics</cp:keywords>"));

        // Verify trim_trailing_empty_para_xml trims trailing <w:p/> only when preceded by content
        let with_trailing = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p><w:p/><w:sectPr/></w:body></w:document>"#;
        let trimmed = trim_trailing_empty_para_xml(with_trailing);
        assert_eq!(
            trimmed,
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#
        );

        // Verify trim_trailing_empty_para_xml ignores <w:sectPrChange><w:sectPr> and inline <w:pPr><w:sectPr>
        let with_sectpr_change = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Hello</w:t></w:r></w:p><w:p/>"#,
            r#"<w:sectPr><w:pgSz w:w="11906"/><w:sectPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:sectPr><w:pgSz w:w="12240"/></w:sectPr></w:sectPrChange></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let trimmed_change = trim_trailing_empty_para_xml(with_sectpr_change);
        assert_eq!(
            trimmed_change,
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Hello</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906"/><w:sectPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:sectPr><w:pgSz w:w="12240"/></w:sectPr></w:sectPrChange></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            )
        );

        let with_inline_sectpr = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906"/></w:sectPr></w:pPr><w:r><w:t>Sec</w:t></w:r></w:p><w:p/>"#,
            r#"</w:body></w:document>"#,
        );
        let trimmed_inline = trim_trailing_empty_para_xml(with_inline_sectpr);
        assert_eq!(
            trimmed_inline,
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906"/></w:sectPr></w:pPr><w:r><w:t>Sec</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            )
        );
    }

    #[test]
    fn create_new_docx_and_ext_opts_report_accurate_sha256_after() {
        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_new_sha");
        let dir = _dir_guard.path().to_path_buf();

        let p1 = dir.join("basic.docx");
        let rep1 = create_new_docx(
            &p1,
            &NewDocOptions {
                preset: NewDocPreset::AcademicEn,
                paper: PaperPreset::A4,
                title: Some("SHA Check".to_string()),
                author: Some("Tester".to_string()),
                force: false,
            },
        )
        .unwrap();
        assert_eq!(rep1.sha256_after.len(), 64);
        assert_eq!(
            rep1.sha256_after,
            crate::sha256_file_hex(&rep1.path).unwrap()
        );

        let p2 = dir.join("ext.docx");
        let rep2 = create_new_docx_with_ext_opts(
            &p2,
            &NewDocExtOptions {
                base: NewDocOptions::default(),
                core: NewDocCoreMetadata {
                    title: Some("Ext Title".to_string()),
                    ..Default::default()
                },
                no_trailing_empty_para: true,
            },
        )
        .unwrap();
        assert_eq!(rep2.sha256_after.len(), 64);
        assert_eq!(
            rep2.sha256_after,
            crate::sha256_file_hex(&rep2.path).unwrap()
        );
    }

    #[test]
    fn instantiate_from_dotx_reports_accurate_sha256_after() {
        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_dotx_sha");
        let dir = _dir_guard.path().to_path_buf();

        let dotx_path = dir.join("tmpl.dotx");
        let base_bytes = build_scaffold_bytes(&NewDocOptions {
            preset: NewDocPreset::Nature,
            paper: PaperPreset::Letter,
            title: Some("Template".to_string()),
            author: None,
            force: true,
        })
        .unwrap();
        fs::write(&dotx_path, &base_bytes).unwrap();

        let out_path = dir.join("instantiated.docx");
        let rep = instantiate_from_dotx(
            &dotx_path,
            &out_path,
            &DotxInstantiateOpts {
                clear_body: true,
                title: Some("Paper".to_string()),
                author: Some("Author".to_string()),
            },
        )
        .unwrap();
        assert_eq!(rep.sha256_after.len(), 64);
        assert_eq!(rep.sha256_after, crate::sha256_file_hex(&rep.path).unwrap());
    }
}
