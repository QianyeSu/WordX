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

/// Summary returned after scaffolding a new `.docx` package.
#[derive(Debug, Clone)]
pub struct NewDocReport {
    pub path: PathBuf,
    pub preset: String,
    pub paper: String,
    pub bytes_written: usize,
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

fn render_document_xml(opts: &NewDocOptions) -> String {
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
            } else {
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

/// Renders a minimal, valid OOXML `.docx` package into raw ZIP bytes.
pub fn build_scaffold_bytes(opts: &NewDocOptions) -> Result<Vec<u8>, PkgError> {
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
    let styles_xml = render_styles_xml(opts.preset);
    let doc_xml = render_document_xml(opts);

    let mut buf = Cursor::new(Vec::new());
    {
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

/// Atomically scaffolds a new `.docx` file at `dest` (refusing to overwrite unless `opts.force`).
pub fn create_new_docx(dest: &Path, opts: &NewDocOptions) -> Result<NewDocReport, PkgError> {
    if dest.exists() && !opts.force {
        return Err(PkgError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "destination '{}' already exists (pass --force to overwrite)",
                dest.display()
            ),
        )));
    }
    let bytes = build_scaffold_bytes(opts)?;
    atomic::write_bytes_atomic(dest, &bytes, true)?;
    Ok(NewDocReport {
        path: dest.to_path_buf(),
        preset: opts.preset.as_str().to_string(),
        paper: opts.paper.as_str().to_string(),
        bytes_written: bytes.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DocxPackage;
    use std::fs;

    #[test]
    fn creates_all_presets_with_paper_sizes_and_force_overwrite_guard() {
        let dir = std::env::temp_dir().join(format!("wordx_new_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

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
        assert!(pkg2.read_part_string("word/document.xml").unwrap().contains("Overwritten"));

        // Verify no leftover .tmp or .backup_session files in dir.
        for entry in fs::read_dir(&dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !name.contains(".wordx.tmp") && !name.contains("backup_session"),
                "unexpected clutter file: {name}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
