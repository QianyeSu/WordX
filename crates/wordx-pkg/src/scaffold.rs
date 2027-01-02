use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use wordx_span::xml_local_name;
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

fn render_template_tokens(template: &str, replacements: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut pos = 0usize;
    while pos < template.len() {
        let rest = &template[pos..];
        let next = replacements
            .iter()
            .filter_map(|&(token, val)| rest.find(token).map(|rel| (rel, token.len(), val)))
            .min_by_key(|&(rel, _, _)| rel);
        let Some((rel, tok_len, val)) = next else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..rel]);
        out.push_str(val);
        pos += rel + tok_len;
    }
    out
}

fn render_core_xml(title: Option<&str>, author: Option<&str>) -> String {
    let title_esc = title.map(escape_xml).unwrap_or_default();
    let author_esc = author.map(escape_xml).unwrap_or_default();
    render_template_tokens(
        CORE_TMPL,
        &[("__TITLE__", &title_esc), ("__AUTHOR__", &author_esc)],
    )
}

fn render_styles_xml(preset: NewDocPreset) -> String {
    let (east_asia, font_size, line_spacing, space_after) = match preset {
        NewDocPreset::Blank => ("SimSun", "22", "259", "160"),
        NewDocPreset::AcademicEn | NewDocPreset::Nature => ("SimSun", "24", "480", "0"),
        NewDocPreset::AcademicZh => ("宋体", "24", "360", "0"),
        NewDocPreset::CoverLetter => ("SimSun", "22", "276", "160"),
    };
    render_template_tokens(
        STYLES_TMPL,
        &[
            ("__EAST_ASIA__", east_asia),
            ("__FONT_SIZE__", font_size),
            ("__LINE_SPACING__", line_spacing),
            ("__SPACE_AFTER__", space_after),
        ],
    )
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

    let title_opt = non_empty_opt(&opts.title);
    let author_opt = non_empty_opt(&opts.author);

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

    render_template_tokens(
        DOC_SHELL_TMPL,
        &[("__BODY__", &body), ("__SECT_PR__", &sect_pr)],
    )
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

    let base_core = render_core_xml(None, None);
    let updated_core = apply_core_metadata_to_xml(&base_core, core);
    pkg.set_part_string("docProps/core.xml", &updated_core);

    if pkg.has_part("[Content_Types].xml") {
        let ct = pkg.read_part_string("[Content_Types].xml")?;
        let has_core_override = XmlTagIter::new(&ct).any(|t| {
            xml_local_name(t.name) == "Override"
                && t.kind != XmlTagKind::Close
                && extract_attr_value(&ct[t.start..t.end], "PartName").is_some_and(|p| {
                    let norm = p.trim();
                    norm.eq_ignore_ascii_case("/docProps/core.xml")
                        || norm.eq_ignore_ascii_case("docProps/core.xml")
                })
        });
        if !has_core_override {
            let override_tag = qualify_child_for_root(&ct, "Types", "Override");
            let override_elem = format!(
                r#"  <{override_tag} PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>"#
            );
            let updated_ct = append_child_to_root(&ct, "Types", &override_elem);
            pkg.set_part_string("[Content_Types].xml", &updated_ct);
        }
    }
    if pkg.has_part("_rels/.rels") {
        let rels = pkg.read_part_string("_rels/.rels")?;
        let mut used_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut has_core_rel = false;
        for t in XmlTagIter::new(&rels) {
            if xml_local_name(t.name) == "Relationship" && t.kind != XmlTagKind::Close {
                let tag_slice = &rels[t.start..t.end];
                if let Some(id) = extract_attr_value(tag_slice, "Id") {
                    used_ids.insert(id);
                }
                let is_core_target = extract_attr_value(tag_slice, "Target").is_some_and(|tgt| {
                    tgt.trim()
                        .replace('\\', "/")
                        .trim_start_matches("./")
                        .trim_start_matches('/')
                        .eq_ignore_ascii_case("docProps/core.xml")
                });
                let is_core_type = extract_attr_value(tag_slice, "Type").is_some_and(|ty| {
                    ty.trim()
                        .to_ascii_lowercase()
                        .ends_with("/metadata/core-properties")
                });
                if is_core_target || is_core_type {
                    has_core_rel = true;
                }
            }
        }
        if !has_core_rel {
            let rid = if !used_ids.iter().any(|id| id.eq_ignore_ascii_case("rIdCore")) {
                "rIdCore".to_string()
            } else {
                let mut idx = 2usize;
                loop {
                    let cand = format!("rIdCore{idx}");
                    if !used_ids.iter().any(|id| id.eq_ignore_ascii_case(&cand)) {
                        break cand;
                    }
                    idx += 1;
                }
            };
            let rel_tag = qualify_child_for_root(&rels, "Relationships", "Relationship");
            let rel_elem = format!(
                r#"  <{rel_tag} Id="{rid}" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>"#
            );
            let updated_rels = append_child_to_root(&rels, "Relationships", &rel_elem);
            pkg.set_part_string("_rels/.rels", &updated_rels);
        }
    }
    Ok(())
}

/// Trims a trailing empty placeholder paragraph (`<w:p/>` or `<w:p></w:p>`) immediately
/// preceding `<w:sectPr` or `</w:body>` when preceded by at least one block element.
pub fn trim_trailing_empty_para_xml(doc_xml: &str) -> String {
    let Ok(Some(BodyLocation::Span {
        inner_start: body_start,
        inner_end: body_end,
    })) = find_body_bounds(doc_xml)
    else {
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
    let Some((empty_start, empty_end)) = find_trailing_empty_para_span(before_sect) else {
        return doc_xml.to_string();
    };
    if !before_sect[empty_end..].trim().is_empty() {
        return doc_xml.to_string();
    }
    let prefix = before_sect[..empty_start].trim_end();
    let has_prior_block = XmlTagIter::new(prefix)
        .any(|t| t.kind != XmlTagKind::Close && matches!(t.name, "w:p" | "w:tbl" | "w:sdt"));
    if !has_prior_block {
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
    let title = non_empty_opt(&core.title).or_else(|| non_empty_opt(&opts.title));
    let author = non_empty_opt(&core.creator).or_else(|| non_empty_opt(&opts.author));
    let mut core_xml = render_core_xml(title, author);
    core_xml = apply_core_metadata_to_xml(
        &core_xml,
        &NewDocCoreMetadata {
            title: None,
            creator: None,
            subject: core.subject.clone(),
            description: core.description.clone(),
            keywords: core.keywords.clone(),
        },
    );

    let styles_xml = render_styles_xml(opts.preset);
    let doc_xml = render_document_xml_with_opts(opts, no_trailing_empty_para);

    let mut buf = Cursor::new(Vec::new());
    {
        #[expect(
            clippy::disallowed_methods,
            reason = "scaffold builder assembling a fresh .docx ZIP package in memory"
        )]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum XmlTagKind {
    Open,
    Close,
    Empty,
}

#[derive(Debug, Clone, Copy)]
struct XmlTag<'a> {
    start: usize,
    end: usize,
    name: &'a str,
    kind: XmlTagKind,
}

struct XmlTagIter<'a> {
    xml: &'a str,
    pos: usize,
}

impl<'a> XmlTagIter<'a> {
    fn new(xml: &'a str) -> Self {
        Self { xml, pos: 0 }
    }
}

impl<'a> Iterator for XmlTagIter<'a> {
    type Item = XmlTag<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.xml.as_bytes();
        while self.pos < bytes.len() {
            let rel_lt = self.xml[self.pos..].find('<')?;
            let start = self.pos + rel_lt;
            let rest = &self.xml[start..];
            if let Some(after_comment) = rest.strip_prefix("<!--") {
                let end_c = after_comment.find("-->")?;
                self.pos = start + 4 + end_c + 3;
                continue;
            }
            if let Some(after_cdata) = rest.strip_prefix("<![CDATA[") {
                let end_cd = after_cdata.find("]]>")?;
                self.pos = start + 9 + end_cd + 3;
                continue;
            }
            if let Some(after_pi) = rest.strip_prefix("<?") {
                let end_pi = after_pi.find("?>")?;
                self.pos = start + 2 + end_pi + 2;
                continue;
            }
            if rest.starts_with("<!") {
                let end = find_tag_close(bytes, start)?;
                self.pos = end;
                continue;
            }
            let end = find_tag_close(bytes, start)?;
            self.pos = end;
            let raw = &self.xml[start..end];
            if let Some(inner) = raw.strip_prefix("</") {
                let name = inner
                    .strip_suffix('>')
                    .unwrap_or(inner)
                    .trim()
                    .split(|c: char| c.is_ascii_whitespace())
                    .next()
                    .unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                return Some(XmlTag {
                    start,
                    end,
                    name,
                    kind: XmlTagKind::Close,
                });
            }
            let inner = raw.get(1..raw.len().saturating_sub(1))?.trim_end();
            let (kind, head) = match inner.strip_suffix('/') {
                Some(h) => (XmlTagKind::Empty, h),
                None => (XmlTagKind::Open, inner),
            };
            let name = head
                .trim_start()
                .split(|c: char| c.is_ascii_whitespace())
                .next()
                .unwrap_or("");
            if name.is_empty() {
                continue;
            }
            return Some(XmlTag {
                start,
                end,
                name,
                kind,
            });
        }
        None
    }
}

fn decode_xml_entity(entity: &str) -> Option<char> {
    match entity {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let num_str = entity.strip_prefix('#')?;
            let code = if let Some(hex) = num_str
                .strip_prefix('x')
                .or_else(|| num_str.strip_prefix('X'))
            {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                num_str.parse::<u32>().ok()?
            };
            char::from_u32(code).filter(|&ch| wordx_span::is_valid_xml_1_0_char(ch))
        }
    }
}

fn unescape_xml_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            let candidate = &after_amp[..semi];
            if !candidate.contains('&')
                && let Some(ch) = decode_xml_entity(candidate)
            {
                out.push(ch);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn extract_attr_value(tag_slice: &str, attr_name: &str) -> Option<String> {
    let bytes = tag_slice.as_bytes();
    let mut i = usize::from(bytes.first() == Some(&b'<'));
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'>' | b'/') {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || matches!(bytes[i], b'>' | b'/') {
            break;
        }
        let key_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        let key = &tag_slice[key_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if let Some(&quote) = bytes.get(i).filter(|&&b| b == b'"' || b == b'\'') {
                i += 1;
                let val_start = i;
                let rel_end = tag_slice[val_start..].find(quote as char)?;
                let val = &tag_slice[val_start..val_start + rel_end];
                i = val_start + rel_end + 1;
                if key == attr_name {
                    return Some(unescape_xml_entities(val));
                }
            } else {
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(bytes[i], b'>' | b'/')
                {
                    i += 1;
                }
            }
        } else if i == key_start {
            i += 1;
        }
    }
    None
}

fn find_matching_close_end<'a>(iter: &mut XmlTagIter<'a>, tag_name: &str) -> Option<usize> {
    let mut depth = 1usize;
    for inner in iter {
        if inner.name == tag_name {
            match inner.kind {
                XmlTagKind::Open => depth += 1,
                XmlTagKind::Close => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(inner.end);
                    }
                }
                XmlTagKind::Empty => {}
            }
        }
    }
    None
}

fn strip_element_by_name(xml: &str, tag_name: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(xml.len());
    let mut rids = Vec::new();
    let mut cursor = 0usize;
    let mut iter = XmlTagIter::new(xml);

    while let Some(tag) = iter.next() {
        if tag.name != tag_name || tag.kind == XmlTagKind::Close {
            continue;
        }
        out.push_str(&xml[cursor..tag.start]);
        if let Some(rid) = extract_attr_value(&xml[tag.start..tag.end], "r:id") {
            rids.push(rid);
        }
        cursor = match tag.kind {
            XmlTagKind::Empty => tag.end,
            XmlTagKind::Open => find_matching_close_end(&mut iter, tag_name).unwrap_or(tag.end),
            XmlTagKind::Close => tag.end,
        };
    }
    out.push_str(&xml[cursor..]);
    (out, rids)
}

fn strip_attached_template_rels(rels_xml: &str, removed_rids: &[String]) -> String {
    let mut out = String::with_capacity(rels_xml.len());
    let mut cursor = 0usize;
    let mut iter = XmlTagIter::new(rels_xml);

    while let Some(tag) = iter.next() {
        if tag.name != "Relationship" || tag.kind == XmlTagKind::Close {
            continue;
        }
        let tag_slice = &rels_xml[tag.start..tag.end];
        let is_attached_type = extract_attr_value(tag_slice, "Type")
            .is_some_and(|t| t.trim().to_ascii_lowercase().ends_with("/attachedtemplate"));
        let is_removed_id = extract_attr_value(tag_slice, "Id")
            .is_some_and(|id| removed_rids.iter().any(|r| r == &id));
        if !is_attached_type && !is_removed_id {
            continue;
        }
        out.push_str(&rels_xml[cursor..tag.start]);
        cursor = match tag.kind {
            XmlTagKind::Empty => tag.end,
            XmlTagKind::Open => {
                find_matching_close_end(&mut iter, "Relationship").unwrap_or(tag.end)
            }
            XmlTagKind::Close => tag.end,
        };
    }
    out.push_str(&rels_xml[cursor..]);
    out
}

enum BodyLocation {
    Empty {
        start: usize,
        end: usize,
    },
    Span {
        inner_start: usize,
        inner_end: usize,
    },
}

fn find_body_bounds(doc_xml: &str) -> Result<Option<BodyLocation>, PkgError> {
    let mut iter = XmlTagIter::new(doc_xml);
    while let Some(tag) = iter.next() {
        if tag.name != "w:body" {
            continue;
        }
        match tag.kind {
            XmlTagKind::Empty => {
                return Ok(Some(BodyLocation::Empty {
                    start: tag.start,
                    end: tag.end,
                }));
            }
            XmlTagKind::Open => {
                let inner_start = tag.end;
                let mut depth = 1usize;
                for inner in &mut iter {
                    if inner.name == "w:body" {
                        match inner.kind {
                            XmlTagKind::Open => depth += 1,
                            XmlTagKind::Close => {
                                depth -= 1;
                                if depth == 0 {
                                    if inner.start < inner_start {
                                        return Err(PkgError::Io(std::io::Error::new(
                                            std::io::ErrorKind::InvalidData,
                                            "template word/document.xml has inverted <w:body> bounds",
                                        )));
                                    }
                                    return Ok(Some(BodyLocation::Span {
                                        inner_start,
                                        inner_end: inner.start,
                                    }));
                                }
                            }
                            XmlTagKind::Empty => {}
                        }
                    }
                }
                return Err(PkgError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "template word/document.xml is missing </w:body>",
                )));
            }
            XmlTagKind::Close => {}
        }
    }
    Ok(None)
}

fn find_trailing_empty_para_span(before_sect: &str) -> Option<(usize, usize)> {
    let mut prev: Option<XmlTag<'_>> = None;
    let mut last: Option<XmlTag<'_>> = None;
    for tag in XmlTagIter::new(before_sect) {
        prev = last;
        last = Some(tag);
    }
    let last_tag = last?;
    if last_tag.name != "w:p" {
        return None;
    }
    match last_tag.kind {
        XmlTagKind::Empty => {
            let raw = &before_sect[last_tag.start..last_tag.end];
            let inner = raw.get(1..raw.len().saturating_sub(1))?.trim_end();
            if inner.strip_suffix('/')?.trim() == "w:p" {
                Some((last_tag.start, last_tag.end))
            } else {
                None
            }
        }
        XmlTagKind::Close => {
            let open_tag = prev?;
            if open_tag.name != "w:p" || open_tag.kind != XmlTagKind::Open {
                return None;
            }
            let open_raw = &before_sect[open_tag.start..open_tag.end];
            let open_inner = open_raw.get(1..open_raw.len().saturating_sub(1))?.trim();
            if open_inner != "w:p" {
                return None;
            }
            if before_sect[open_tag.end..last_tag.start].trim().is_empty() {
                Some((open_tag.start, last_tag.end))
            } else {
                None
            }
        }
        XmlTagKind::Open => None,
    }
}

fn clear_body_preserving_root_and_sectpr(doc_xml: &str) -> Result<String, PkgError> {
    let Some(loc) = find_body_bounds(doc_xml)? else {
        return Err(PkgError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "template word/document.xml is missing <w:body>",
        )));
    };
    let (body_start, body_end) = match loc {
        BodyLocation::Empty { start, end } => {
            let rel_slash = doc_xml[start..end].rfind('/').ok_or_else(|| {
                PkgError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "malformed <w:body/> tag in template word/document.xml",
                ))
            })?;
            let slash = start + rel_slash;
            let mut out = String::with_capacity(doc_xml.len() + 16);
            out.push_str(doc_xml[..slash].trim_end());
            out.push_str("><w:p/></w:body>");
            out.push_str(&doc_xml[end..]);
            return Ok(out);
        }
        BodyLocation::Span {
            inner_start,
            inner_end,
        } => (inner_start, inner_end),
    };

    let inner = &doc_xml[body_start..body_end];
    let mut depth = 0usize;
    let mut last_sect_start: Option<usize> = None;
    let mut last_sect_pr: Option<&str> = None;

    for tag in XmlTagIter::new(inner) {
        match tag.kind {
            XmlTagKind::Close => {
                depth = depth.saturating_sub(1);
                if depth == 0
                    && let Some(sect_s) = last_sect_start.take()
                    && tag.name == "w:sectPr"
                {
                    last_sect_pr = Some(&inner[sect_s..tag.end]);
                }
            }
            XmlTagKind::Empty => {
                if depth == 0 && tag.name == "w:sectPr" {
                    last_sect_pr = Some(&inner[tag.start..tag.end]);
                }
            }
            XmlTagKind::Open => {
                if depth == 0 && tag.name == "w:sectPr" {
                    last_sect_start = Some(tag.start);
                }
                depth += 1;
            }
        }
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

fn xml_tag_prefix(qname: &str) -> Option<&str> {
    qname.split_once(':').map(|(prefix, _)| prefix)
}

fn root_tag_slice<'a>(xml: &'a str, local_root: &str) -> Option<(XmlTag<'a>, &'a str)> {
    XmlTagIter::new(xml)
        .find(|t| t.kind != XmlTagKind::Close && xml_local_name(t.name) == local_root)
        .map(|t| (t, &xml[t.start..t.end]))
}

fn qualify_child_for_root(xml: &str, root_local: &str, child_local: &str) -> String {
    if let Some((root_tag, root_slice)) = root_tag_slice(xml, root_local)
        && extract_attr_value(root_slice, "xmlns").is_none()
        && let Some(prefix) = xml_tag_prefix(root_tag.name)
    {
        return format!("{prefix}:{child_local}");
    }
    child_local.to_string()
}

fn append_child_to_root(xml: &str, root_local_name: &str, child_xml: &str) -> String {
    let mut depth = 0usize;
    for tag in XmlTagIter::new(xml) {
        if xml_local_name(tag.name) != root_local_name {
            continue;
        }
        match tag.kind {
            XmlTagKind::Empty if depth == 0 => {
                if let Some(rel_slash) = xml[tag.start..tag.end].rfind('/') {
                    let slash = tag.start + rel_slash;
                    let mut out =
                        String::with_capacity(xml.len() + child_xml.len() + tag.name.len() + 4);
                    out.push_str(xml[..slash].trim_end());
                    out.push('>');
                    out.push_str(child_xml);
                    out.push_str("</");
                    out.push_str(tag.name);
                    out.push('>');
                    out.push_str(&xml[tag.end..]);
                    return out;
                }
            }
            XmlTagKind::Open => depth += 1,
            XmlTagKind::Close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let mut out = String::with_capacity(xml.len() + child_xml.len());
                    out.push_str(&xml[..tag.start]);
                    out.push_str(child_xml);
                    out.push_str(&xml[tag.start..]);
                    return out;
                }
            }
            XmlTagKind::Empty => {}
        }
    }
    xml.to_string()
}

fn resolve_core_prop_tag(core_xml: &str, tag: &str) -> String {
    if let Some(local) = tag.strip_prefix("cp:")
        && let Some((root_tag, root_slice)) = root_tag_slice(core_xml, "coreProperties")
        && extract_attr_value(root_slice, "xmlns:cp").is_none()
    {
        return match xml_tag_prefix(root_tag.name) {
            Some(prefix) => format!("{prefix}:{local}"),
            None => local.to_string(),
        };
    }
    tag.to_string()
}

fn upsert_core_elem(core_xml: &str, tag: &str, value: &str) -> String {
    let resolved_tag = resolve_core_prop_tag(core_xml, tag);
    let escaped = escape_xml(value.trim());
    let mut iter = XmlTagIter::new(core_xml);
    while let Some(t) = iter.next() {
        if t.name != resolved_tag {
            continue;
        }
        let end = match t.kind {
            XmlTagKind::Empty => Some(t.end),
            XmlTagKind::Open => find_matching_close_end(&mut iter, t.name),
            XmlTagKind::Close => None,
        };
        if let Some(elem_end) = end {
            let mut out = String::with_capacity(core_xml.len() + escaped.len());
            out.push_str(&core_xml[..t.start]);
            out.push('<');
            out.push_str(&resolved_tag);
            out.push('>');
            out.push_str(&escaped);
            out.push_str("</");
            out.push_str(&resolved_tag);
            out.push('>');
            out.push_str(&core_xml[elem_end..]);
            return out;
        }
    }
    let new_elem = format!("  <{resolved_tag}>{escaped}</{resolved_tag}>\n");
    append_child_to_root(core_xml, "coreProperties", &new_elem)
}

fn detect_paper_from_doc_xml(doc_xml: &str) -> String {
    let mut skip_depth = 0usize;
    for tag in XmlTagIter::new(doc_xml) {
        if matches!(tag.name, "mc:Fallback" | "w:sectPrChange") {
            match tag.kind {
                XmlTagKind::Open => skip_depth += 1,
                XmlTagKind::Close => skip_depth = skip_depth.saturating_sub(1),
                XmlTagKind::Empty => {}
            }
            continue;
        }
        if skip_depth == 0
            && tag.name == "w:pgSz"
            && tag.kind != XmlTagKind::Close
            && let Some(w) = extract_attr_value(&doc_xml[tag.start..tag.end], "w:w")
        {
            if w == "12240" {
                return "letter".to_string();
            }
            if w == "11906" {
                return "a4".to_string();
            }
        }
    }
    "template".to_string()
}

fn is_macro_or_activex_part_name(part_name: &str) -> bool {
    let norm = crate::normalize_part_name(part_name).to_ascii_lowercase();
    if norm.ends_with('/') {
        return false;
    }
    let base = norm.rsplit('/').next().unwrap_or(&norm);
    base == "vbaproject.bin"
        || base == "vbadata.xml"
        || norm.starts_with("activex/")
        || norm.contains("/activex/")
        || base.starts_with("attachedtoolbars")
}

/// In-memory `.docx` package prepared from a macro-free `.dotx` Word template.
pub struct PreparedDotxPackage {
    /// Prepared package with rewritten document content types, stripped `w:attachedTemplate`,
    /// and optionally cleared body.
    pub package: crate::DocxPackage,
    /// Detected template paper size (`"a4"`, `"letter"`, or `"template"`).
    pub paper: String,
}

/// Prepares an in-memory [`crate::DocxPackage`] from a macro-free `.dotx` Word template.
///
/// Rejects macro-enabled `.dotm` files and templates containing VBA/ActiveX parts, rewrites
/// `[Content_Types].xml` template content types (`template.main+xml` -> `document.main+xml`),
/// strips `<w:attachedTemplate>` from `word/settings.xml` and `word/_rels/settings.xml.rels`,
/// detects the template paper size, and optionally clears body blocks while preserving
/// `<w:sectPr>` and styles/themes/headers/footers.
pub fn prepare_package_from_dotx(
    dotx_path: &Path,
    clear_body: bool,
) -> Result<PreparedDotxPackage, PkgError> {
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
        if is_macro_or_activex_part_name(&part) {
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
        let updated_ct = ct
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
    if clear_body {
        let cleared_doc = clear_body_preserving_root_and_sectpr(&doc_xml)?;
        pkg.set_part_string("word/document.xml", &cleared_doc);
    }

    Ok(PreparedDotxPackage {
        package: pkg,
        paper,
    })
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
    let mut prepared = prepare_package_from_dotx(dotx_path, opts.clear_body)?;

    apply_core_metadata_to_pkg(
        &mut prepared.package,
        &NewDocCoreMetadata {
            title: opts.title.clone(),
            creator: opts.author.clone(),
            ..Default::default()
        },
    )?;

    let save_rep = prepared.package.save_atomic(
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
        paper: prepared.paper,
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

    #[test]
    fn scaffold_prevents_chained_token_injection_and_whitespace_core_shadowing() {
        let bytes = build_scaffold_bytes_with_core(
            &NewDocOptions {
                preset: NewDocPreset::AcademicEn,
                paper: PaperPreset::A4,
                title: Some("Study of __SECT_PR__ and __AUTHOR__ tokens".to_string()),
                author: Some("Author __TITLE__ Name".to_string()),
                force: true,
            },
            &NewDocCoreMetadata {
                title: Some("   \t ".to_string()),
                creator: Some(" \n  ".to_string()),
                ..Default::default()
            },
            false,
        )
        .unwrap();
        let pkg = DocxPackage::from_bytes(bytes).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        wordx_span::verify_well_formed_xml(&doc_xml).unwrap();
        assert!(doc_xml.contains("<w:t>Study of __SECT_PR__ and __AUTHOR__ tokens</w:t>"));
        assert_eq!(doc_xml.matches("<w:sectPr>").count(), 1);

        let core_xml = pkg.read_part_string("docProps/core.xml").unwrap();
        wordx_span::verify_well_formed_xml(&core_xml).unwrap();
        assert!(
            core_xml.contains("<dc:title>Study of __SECT_PR__ and __AUTHOR__ tokens</dc:title>")
        );
        assert!(core_xml.contains("<dc:creator>Author __TITLE__ Name</dc:creator>"));
        assert!(core_xml.contains("<cp:lastModifiedBy>Author __TITLE__ Name</cp:lastModifiedBy>"));

        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_dotx_tokens");
        let dir = _dir_guard.path().to_path_buf();
        let base = build_scaffold_bytes(&NewDocOptions::default()).unwrap();
        let mut tpkg = DocxPackage::from_bytes(base).unwrap();
        tpkg.remove_part("docProps/core.xml");
        let dotx_path = dir.join("no_core.dotx");
        tpkg.save_atomic(&dotx_path, crate::SaveOptions::default())
            .unwrap();

        let out_path = dir.join("from_no_core.docx");
        instantiate_from_dotx(
            &dotx_path,
            &out_path,
            &DotxInstantiateOpts {
                clear_body: false,
                title: Some("Paper __AUTHOR__".to_string()),
                author: Some("Bob __TITLE__".to_string()),
            },
        )
        .unwrap();
        let out_pkg = DocxPackage::open(&out_path).unwrap();
        let out_core = out_pkg.read_part_string("docProps/core.xml").unwrap();
        wordx_span::verify_well_formed_xml(&out_core).unwrap();
        assert!(out_core.contains("<dc:title>Paper __AUTHOR__</dc:title>"));
        assert!(out_core.contains("<dc:creator>Bob __TITLE__</dc:creator>"));
    }

    #[test]
    fn xml_helpers_handle_comments_whitespace_closing_tags_and_self_closing_roots() {
        let doc_with_comments = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<!-- <w:body><w:p><w:r><w:t>Fake</w:t></w:r></w:p></w:body> -->"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<!-- <w:pgSz w:w="12240"/> -->"#,
            r#"<w:p><w:r><w:t>Body text</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr >"#,
            r#"</w:body >"#,
            r#"<!-- </w:body> -->"#,
            r#"</w:document>"#,
        );
        assert_eq!(detect_paper_from_doc_xml(doc_with_comments), "a4");
        let cleared = clear_body_preserving_root_and_sectpr(doc_with_comments).unwrap();
        wordx_span::verify_well_formed_xml(&cleared).unwrap();
        assert!(!cleared.contains("Body text"));
        assert!(
            cleared.contains("<!-- <w:body><w:p><w:r><w:t>Fake</w:t></w:r></w:p></w:body> -->")
        );
        assert!(cleared.contains(r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr >"#));

        let trim_with_comments = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<!-- <w:body> -->"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:t>Real</w:t></w:r></w:p><w:p ></w:p ><w:sectPr /></w:body >"#,
            r#"<!-- </w:body> -->"#,
            r#"</w:document>"#,
        );
        let trimmed = trim_trailing_empty_para_xml(trim_with_comments);
        assert_eq!(
            trimmed,
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<!-- <w:body> -->"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r><w:t>Real</w:t></w:r></w:p><w:sectPr /></w:body >"#,
                r#"<!-- </w:body> -->"#,
                r#"</w:document>"#,
            )
        );

        let only_comment_before_empty = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body><!-- <w:p> --><w:p/><w:sectPr/></w:body></w:document>"#,
        );
        assert_eq!(
            trim_trailing_empty_para_xml(only_comment_before_empty),
            only_comment_before_empty
        );

        assert_eq!(
            extract_attr_value(
                r#"<Relationship customId="fake" Target="a?Id='x'" Id = 'rId9'/>"#,
                "Id"
            )
            .as_deref(),
            Some("rId9")
        );

        let settings = concat!(
            r#"<w:settings>"#,
            r#"<!-- <w:attachedTemplate r:id="rIdFake"/> -->"#,
            r#"<w:attachedTemplate r:id="rId9">ignored</w:attachedTemplate >"#,
            r#"<w:zoom w:percent="100"/>"#,
            r#"</w:settings>"#,
        );
        let (stripped, rids) = strip_element_by_name(settings, "w:attachedTemplate");
        assert_eq!(rids, vec!["rId9".to_string()]);
        assert!(stripped.contains(r#"<!-- <w:attachedTemplate r:id="rIdFake"/> -->"#));
        assert!(!stripped.contains(r#"rId9"#));

        let self_closing_core = r#"<?xml version="1.0" encoding="UTF-8"?><!-- <dc:title>Fake</dc:title> --><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"/>"#;
        let up_core = upsert_core_elem(self_closing_core, "dc:title", "Real Title");
        wordx_span::verify_well_formed_xml(&up_core).unwrap();
        assert!(up_core.contains("<!-- <dc:title>Fake</dc:title> -->"));
        assert!(up_core.contains("<dc:title>Real Title</dc:title>"));

        let core_with_prefix = r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:titleExtra>x</dc:titleExtra><dc:title>Old</dc:title ></cp:coreProperties>"#;
        let up_core2 = upsert_core_elem(core_with_prefix, "dc:title", "New");
        assert!(up_core2.contains("<dc:titleExtra>x</dc:titleExtra><dc:title>New</dc:title>"));

        let base_bytes = build_scaffold_bytes(&NewDocOptions::default()).unwrap();
        let mut pkg = DocxPackage::from_bytes(base_bytes).unwrap();
        pkg.remove_part("docProps/core.xml");
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><!-- <Override PartName="/docProps/core.xml"/> --><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
        );
        pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><!-- Target="docProps/core.xml" --><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdCore" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXml" Target="custom.xml"/></Relationships>"#,
        );
        apply_core_metadata_to_pkg(
            &mut pkg,
            &NewDocCoreMetadata {
                title: Some("Self Closing Root".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        wordx_span::verify_well_formed_xml(&ct).unwrap();
        assert!(ct.contains(r#"<Override PartName="/docProps/core.xml""#));

        let rels = pkg.read_part_string("_rels/.rels").unwrap();
        wordx_span::verify_well_formed_xml(&rels).unwrap();
        assert_eq!(rels.matches(r#"Id="rIdCore""#).count(), 1);
        assert!(rels.contains(r#"Target="docProps/core.xml""#));
    }

    #[test]
    fn instantiate_from_dotx_macro_activex_guard_matches_part_segments() {
        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_dotx_guard");
        let dir = _dir_guard.path().to_path_buf();
        let base_bytes = build_scaffold_bytes(&NewDocOptions::default()).unwrap();

        // 1. Benign media asset & empty word/activeX/ directory entry should pass.
        let benign_dotx = dir.join("benign_media_and_dir.dotx");
        {
            let base_pkg = DocxPackage::from_bytes(base_bytes.clone()).unwrap();
            let mut buf = Cursor::new(Vec::new());
            #[expect(
                clippy::disallowed_methods,
                reason = "test fixture ZIP containing an explicit directory entry"
            )]
            let mut writer = ZipWriter::new(&mut buf);
            let zopts =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for part in base_pkg.part_names() {
                let data = base_pkg.read_part_bytes(&part).unwrap();
                writer.start_file(&part, zopts).unwrap();
                writer.write_all(&data).unwrap();
            }
            writer.add_directory("word/activeX/", zopts).unwrap();
            writer
                .start_file("word/media/activex_diagram.png", zopts)
                .unwrap();
            writer.write_all(b"\x89PNG\r\n\x1a\n").unwrap();
            writer.finish().unwrap();
            fs::write(&benign_dotx, buf.into_inner()).unwrap();
        }
        let benign_out = dir.join("benign_out.docx");
        instantiate_from_dotx(&benign_dotx, &benign_out, &DotxInstantiateOpts::default()).unwrap();
        let out_pkg = DocxPackage::open(&benign_out).unwrap();
        assert!(out_pkg.has_part("word/media/activex_diagram.png"));

        // 2. word/attachedToolbars.bin and top-level activeX/ctrl1.xml must be rejected.
        for (idx, bad_part) in ["word/attachedToolbars.bin", "activeX/ctrl1.xml"]
            .into_iter()
            .enumerate()
        {
            let mut bad_pkg = DocxPackage::from_bytes(base_bytes.clone()).unwrap();
            bad_pkg.set_part_bytes(bad_part, vec![1, 2, 3]);
            let bad_dotx = dir.join(format!("bad_{idx}.dotx"));
            bad_pkg
                .save_atomic(&bad_dotx, crate::SaveOptions::default())
                .unwrap();
            let err = instantiate_from_dotx(
                &bad_dotx,
                &dir.join(format!("bad_out_{idx}.docx")),
                &DotxInstantiateOpts::default(),
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("macro/ActiveX"),
                "expected macro/ActiveX rejection for {bad_part}, got: {err}"
            );
        }
    }

    #[test]
    fn styles_template_code_char_follows_ct_rpr_order() {
        let styles = render_styles_xml(NewDocPreset::Blank);
        let start = styles.find(r#"w:styleId="CodeChar""#).unwrap();
        let end = styles[start..].find("</w:style>").unwrap() + start;
        let block = &styles[start..end];
        let rfonts = block.find("<w:rFonts").unwrap();
        let sz = block.find("<w:sz ").unwrap();
        let sz_cs = block.find("<w:szCs ").unwrap();
        let shd = block.find("<w:shd ").unwrap();
        assert!(rfonts < sz && sz < sz_cs && sz_cs < shd);
    }

    #[test]
    fn extract_attr_value_and_root_helpers_handle_char_refs_and_prefixed_or_default_ns_roots() {
        assert_eq!(
            extract_attr_value(
                r#"<Relationship Id="rId&#x39;" Target="docProps&#47;core.xml" Name="a&#38;lt;b&#x26;c"/>"#,
                "Id"
            )
            .as_deref(),
            Some("rId9")
        );
        assert_eq!(
            extract_attr_value(
                r#"<Relationship Id="rId&#x39;" Target="docProps&#47;core.xml" Name="a&#38;lt;b&#x26;c"/>"#,
                "Target"
            )
            .as_deref(),
            Some("docProps/core.xml")
        );
        assert_eq!(
            extract_attr_value(
                r#"<Relationship Id="rId&#x39;" Target="docProps&#47;core.xml" Name="a&#38;lt;b&#x26;c"/>"#,
                "Name"
            )
            .as_deref(),
            Some("a&lt;b&c")
        );

        let unprefixed_core = r#"<?xml version="1.0" encoding="UTF-8"?><coreProperties xmlns="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"/>"#;
        let updated_unprefixed = apply_core_metadata_to_xml(
            unprefixed_core,
            &NewDocCoreMetadata {
                title: Some("Default NS Title".to_string()),
                creator: Some("Ada".to_string()),
                keywords: Some("alpha, beta".to_string()),
                ..Default::default()
            },
        );
        wordx_span::verify_well_formed_xml(&updated_unprefixed).unwrap();
        assert!(updated_unprefixed.contains("<dc:title>Default NS Title</dc:title>"));
        assert!(updated_unprefixed.contains("<lastModifiedBy>Ada</lastModifiedBy>"));
        assert!(updated_unprefixed.contains("<keywords>alpha, beta</keywords>"));
        assert!(!updated_unprefixed.contains("cp:"));
        assert!(updated_unprefixed.ends_with("</coreProperties>"));

        let custom_ns_core = r#"<?xml version="1.0" encoding="UTF-8"?><ns0:coreProperties xmlns:ns0="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><ns0:keywords>old</ns0:keywords></ns0:coreProperties>"#;
        let updated_custom = apply_core_metadata_to_xml(
            custom_ns_core,
            &NewDocCoreMetadata {
                creator: Some("Bob".to_string()),
                keywords: Some("new".to_string()),
                ..Default::default()
            },
        );
        wordx_span::verify_well_formed_xml(&updated_custom).unwrap();
        assert!(updated_custom.contains("<ns0:keywords>new</ns0:keywords>"));
        assert!(updated_custom.contains("<ns0:lastModifiedBy>Bob</ns0:lastModifiedBy>"));
        assert!(!updated_custom.contains("cp:"));

        let base_bytes = build_scaffold_bytes(&NewDocOptions::default()).unwrap();
        let mut pkg = DocxPackage::from_bytes(base_bytes).unwrap();
        pkg.remove_part("docProps/core.xml");
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><ct:Types xmlns:ct="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
        );
        pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><r:Relationships xmlns:r="http://schemas.openxmlformats.org/package/2006/relationships"><r:Relationship Id="rId&#x43;ore" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXml" Target="custom.xml"/></r:Relationships>"#,
        );
        apply_core_metadata_to_pkg(
            &mut pkg,
            &NewDocCoreMetadata {
                title: Some("Prefixed Roots".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        wordx_span::verify_well_formed_xml(&ct).unwrap();
        assert!(ct.contains(r#"<ct:Override PartName="/docProps/core.xml""#));
        assert!(ct.ends_with("</ct:Types>"));

        let rels = pkg.read_part_string("_rels/.rels").unwrap();
        wordx_span::verify_well_formed_xml(&rels).unwrap();
        assert!(rels.contains(r#"<r:Relationship Id="rIdCore2""#));
        assert!(rels.ends_with("</r:Relationships>"));
    }

    #[test]
    fn prepare_package_from_dotx_rewrites_in_memory_and_enforces_macro_guards() {
        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_prepare_dotx_mem");
        let dir = _dir_guard.path();
        let dotx_path = dir.join("branded.dotx");
        let dotm_path = dir.join("macro.dotm");
        let vba_dotx = dir.join("sneaky_vba.dotx");

        let base_bytes = build_scaffold_bytes(&NewDocOptions {
            preset: NewDocPreset::Blank,
            paper: PaperPreset::Letter,
            title: Some("Template Title".to_string()),
            author: Some("Template Author".to_string()),
            force: true,
        })
        .unwrap();
        let mut pkg = DocxPackage::from_bytes(base_bytes).unwrap();
        let ct = pkg
            .read_part_string("[Content_Types].xml")
            .unwrap()
            .replace(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml",
            );
        pkg.set_part_string("[Content_Types].xml", &ct);
        pkg.set_part_string(
            "word/settings.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:attachedTemplate r:id="rIdTpl"/></w:settings>"#,
        );
        let doc = pkg.read_part_string("word/document.xml").unwrap().replace(
            "<w:sectPr",
            "<w:p><w:r><w:t>Template Sample Paragraph</w:t></w:r></w:p><w:sectPr",
        );
        pkg.set_part_string("word/document.xml", &doc);
        pkg.save_atomic(&dotx_path, crate::SaveOptions::default())
            .unwrap();
        fs::copy(&dotx_path, &dotm_path).unwrap();

        pkg.set_part_bytes("word/vbaProject.bin", vec![0xD0, 0xCF, 0x11, 0xE0]);
        pkg.save_atomic(&vba_dotx, crate::SaveOptions::default())
            .unwrap();

        let kept = prepare_package_from_dotx(&dotx_path, false).unwrap();
        assert_eq!(kept.paper, "letter");
        assert!(
            kept.package
                .read_part_string("[Content_Types].xml")
                .unwrap()
                .contains("wordprocessingml.document.main+xml")
        );
        assert!(
            !kept
                .package
                .read_part_string("word/settings.xml")
                .unwrap()
                .contains("attachedTemplate")
        );
        assert!(
            kept.package
                .read_part_string("word/document.xml")
                .unwrap()
                .contains("Template Sample Paragraph")
        );

        let cleared = prepare_package_from_dotx(&dotx_path, true).unwrap();
        let cleared_doc = cleared
            .package
            .read_part_string("word/document.xml")
            .unwrap();
        assert!(!cleared_doc.contains("Template Sample Paragraph"));
        assert!(cleared_doc.contains("<w:p/><w:sectPr"));

        assert!(prepare_package_from_dotx(&dotm_path, true).is_err());
        assert!(prepare_package_from_dotx(&vba_dotx, true).is_err());
    }
}
