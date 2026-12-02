use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};
use wordx_pkg::{
    DocxPackage, NewDocOptions, NewDocPreset, PaperPreset, SaveOptions, create_new_docx,
};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create_unique(tag: &str) -> Self {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "wordx_{tag}_{}_{}_{}",
            std::process::id(),
            nanos,
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    #[allow(dead_code)]
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl std::ops::Deref for TempDirGuard {
    type Target = std::path::Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<std::path::Path> for TempDirGuard {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp_test_dir(tag: &str) -> TempDirGuard {
    TempDirGuard::create_unique(tag)
}

fn escape_xml_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn zotero_field_xml(citation_id: &str, items: Vec<Value>, placeholder: &str) -> String {
    let payload = json!({
        "citationID": citation_id,
        "properties": {
            "formattedCitation": placeholder,
            "plainCitation": placeholder,
            "noteIndex": 0
        },
        "citationItems": items,
        "schema": "https://github.com/citation-style-language/schema/raw/master/csl-citation.json"
    });
    let instr = escape_xml_text(&format!(" ADDIN ZOTERO_ITEM CSL_CITATION {payload} "));
    let disp = escape_xml_text(placeholder);
    format!(
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve">{instr}</w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>{disp}</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#
    )
}

fn item_entry(
    key: &str,
    authors: &[(&str, &str)],
    year: i32,
    title: &str,
    prefix: Option<&str>,
    label: Option<&str>,
    locator: Option<&str>,
) -> Value {
    let author_arr: Vec<Value> = authors
        .iter()
        .map(|(family, given)| json!({ "family": family, "given": given }))
        .collect();
    let mut item = serde_json::Map::new();
    item.insert("id".to_string(), json!(key));
    item.insert(
        "uris".to_string(),
        json!([format!("http://zotero.org/users/1/items/{key}")]),
    );
    if let Some(p) = prefix {
        item.insert("prefix".to_string(), json!(p));
    }
    if let Some(l) = label {
        item.insert("label".to_string(), json!(l));
    }
    if let Some(loc) = locator {
        item.insert("locator".to_string(), json!(loc));
    }
    item.insert(
        "itemData".to_string(),
        json!({
            "id": key,
            "type": "article-journal",
            "title": title,
            "author": author_arr,
            "issued": { "date-parts": [[year]] },
            "container-title": "Journal of Testing"
        }),
    );
    Value::Object(item)
}

fn save_doc_with_paragraphs(path: &PathBuf, paragraphs_xml: &[String]) {
    create_new_docx(
        path,
        &NewDocOptions {
            preset: NewDocPreset::Blank,
            paper: PaperPreset::A4,
            title: None,
            author: None,
            force: true,
        },
    )
    .unwrap();
    let mut pkg = DocxPackage::open(path).unwrap();
    let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
    let body_end = doc_xml.rfind("<w:sectPr").unwrap();
    let body_start = doc_xml.find("<w:body>").unwrap() + "<w:body>".len();
    let mut rebuilt = String::new();
    rebuilt.push_str(&doc_xml[..body_start]);
    for p in paragraphs_xml {
        rebuilt.push_str("<w:p>");
        rebuilt.push_str(p);
        rebuilt.push_str("</w:p>");
    }
    rebuilt.push_str(&doc_xml[body_end..]);
    pkg.set_part_string("word/document.xml", &rebuilt);
    pkg.save_atomic(
        path,
        SaveOptions {
            session_backup: false,
            strip_quarantine: false,
            expected_sha256: None,
        },
    )
    .unwrap();
}

#[test]
fn cli_sync_preview_apa7_disambiguates_teams_and_collapses_same_author() {
    let dir = temp_test_dir("cite_apa7_reg");
    let doc_path = dir.join("apa7.docx");

    let team_a = || {
        item_entry(
            "TA24",
            &[("Smith", "Alice"), ("Jones", "Bob"), ("Lee", "Carol")],
            2024,
            "Team Alpha Study",
            None,
            None,
            None,
        )
    };
    let team_b = || {
        item_entry(
            "TB24",
            &[("Smith", "Alice"), ("Brown", "David"), ("White", "Eve")],
            2024,
            "Team Beta Study",
            None,
            None,
            None,
        )
    };
    let taylor_1 = item_entry(
        "TY24A",
        &[("Taylor", "Frank")],
        2024,
        "Alpha Single Author Study",
        None,
        None,
        None,
    );
    let taylor_2 = item_entry(
        "TY24B",
        &[("Taylor", "Frank")],
        2024,
        "Beta Single Author Study",
        None,
        None,
        None,
    );
    let adams_20 = item_entry(
        "AD20",
        &[("Adams", "Grace")],
        2020,
        "Earlier Adams Study",
        None,
        None,
        None,
    );
    let adams_21 = item_entry(
        "AD21",
        &[("Adams", "Grace")],
        2021,
        "Later Adams Study",
        None,
        None,
        None,
    );

    let p1 = format!(
        "<w:r><w:t xml:space=\"preserve\">Multi-team claim </w:t></w:r>{}<w:r><w:t>.</w:t></w:r>",
        zotero_field_xml("cid_teams", vec![team_a(), team_b()], "(placeholder1)")
    );
    let p2 = format!(
        "<w:r><w:t xml:space=\"preserve\">Identical team suffix </w:t></w:r>{}<w:r><w:t>.</w:t></w:r>",
        zotero_field_xml("cid_same_yr", vec![taylor_1, taylor_2], "(placeholder2)")
    );
    let p3 = format!(
        "<w:r><w:t xml:space=\"preserve\">Repeated author multi-year </w:t></w:r>{}<w:r><w:t>.</w:t></w:r>",
        zotero_field_xml("cid_multi_yr", vec![adams_20, adams_21], "(placeholder3)")
    );
    save_doc_with_paragraphs(&doc_path, &[p1, p2, p3]);

    let bin = env!("CARGO_BIN_EXE_wordx");
    let out = Command::new(bin)
        .args(["cite", "sync-preview"])
        .arg(&doc_path)
        .args(["--style-mode", "apa7", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        std::str::from_utf8(&out.stderr).unwrap_or("<non-utf8>")
    );

    let rep: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rep["fields_scanned"], 3);
    assert_eq!(rep["fields_updated"], 3);

    let after_list: Vec<&str> = rep["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["after"].as_str().unwrap())
        .collect();
    assert_eq!(
        after_list[0],
        "(Smith, Jones, et al., 2024; Smith, Brown, et al., 2024)"
    );
    assert_eq!(after_list[1], "(Taylor, 2024a, 2024b)");
    assert_eq!(after_list[2], "(Adams, 2020, 2021)");

    let reopened = DocxPackage::open(&doc_path).unwrap();
    let updated_doc_xml = reopened.read_part_string("word/document.xml").unwrap();
    assert!(updated_doc_xml.contains("(Smith, Jones, et al., 2024; Smith, Brown, et al., 2024)"));
    assert!(updated_doc_xml.contains("(Taylor, 2024a, 2024b)"));
    assert!(updated_doc_xml.contains("(Adams, 2020, 2021)"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_sync_preview_numeric_preserves_prefix_label_locator_and_suffix() {
    let dir = temp_test_dir("cite_num_reg");
    let src_path = dir.join("numeric_src.docx");
    let gbt_out = dir.join("numeric_gbt.docx");
    let ieee_out = dir.join("numeric_ieee.docx");
    let nature_out = dir.join("numeric_nature.docx");

    let n1_loc = item_entry(
        "NUM1",
        &[("Smith", "Alice")],
        2020,
        "First Numeric Paper",
        None,
        Some("page"),
        Some("42"),
    );
    let n2_pref = item_entry(
        "NUM2",
        &[("Jones", "Bob")],
        2021,
        "Second Numeric Paper",
        Some("see "),
        Some("section"),
        Some("3"),
    );
    let n1_plain = item_entry(
        "NUM1",
        &[("Smith", "Alice")],
        2020,
        "First Numeric Paper",
        None,
        None,
        None,
    );
    let n2_plain = item_entry(
        "NUM2",
        &[("Jones", "Bob")],
        2021,
        "Second Numeric Paper",
        None,
        None,
        None,
    );
    let n3_plain = item_entry(
        "NUM3",
        &[("Lee", "Carol")],
        2022,
        "Third Numeric Paper",
        None,
        None,
        None,
    );

    let p1 = format!(
        "<w:r><w:t>First </w:t></w:r>{}<w:r><w:t>.</w:t></w:r>",
        zotero_field_xml("cid_n1", vec![n1_loc], "[1]")
    );
    let p2 = format!(
        "<w:r><w:t>Second </w:t></w:r>{}<w:r><w:t>.</w:t></w:r>",
        zotero_field_xml("cid_n2", vec![n2_pref], "[2]")
    );
    let p3 = format!(
        "<w:r><w:t>Range </w:t></w:r>{}<w:r><w:t>.</w:t></w:r>",
        zotero_field_xml("cid_n3", vec![n1_plain, n2_plain, n3_plain], "[1-3]")
    );
    save_doc_with_paragraphs(&src_path, &[p1, p2, p3]);

    let bin = env!("CARGO_BIN_EXE_wordx");

    let run_mode = |mode: &str, dest: &PathBuf| -> Value {
        let out = Command::new(bin)
            .args(["cite", "sync-preview"])
            .arg(&src_path)
            .args(["--style-mode", mode, "--output"])
            .arg(dest)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "mode {mode} stderr: {}",
            std::str::from_utf8(&out.stderr).unwrap_or("<non-utf8>")
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let gbt_rep = run_mode("gbt7714-numeric", &gbt_out);
    let gbt_after: Vec<&str> = gbt_rep["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["after"].as_str().unwrap())
        .collect();
    assert_eq!(gbt_after, vec!["[1, p. 42]", "[see 2, sec. 3]", "[1–3]"]);

    let ieee_rep = run_mode("ieee", &ieee_out);
    let ieee_after: Vec<&str> = ieee_rep["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["after"].as_str().unwrap())
        .collect();
    assert_eq!(ieee_after, vec!["[1, p. 42]", "[see 2, sec. 3]", "[1]–[3]"]);

    let nature_rep = run_mode("nature", &nature_out);
    let nature_after: Vec<&str> = nature_rep["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["after"].as_str().unwrap())
        .collect();
    assert_eq!(nature_after, vec!["1, p. 42", "see 2, sec. 3", "1–3"]);

    let read_gbt = Command::new(bin)
        .args(["read"])
        .arg(&gbt_out)
        .args(["--format", "json"])
        .output()
        .unwrap();
    assert_eq!(read_gbt.status.code(), Some(0));
    let read_text = String::from_utf8(read_gbt.stdout).unwrap();
    assert!(read_text.contains("[1, p. 42]"));
    assert!(read_text.contains("[see 2, sec. 3]"));
    assert!(read_text.contains("[1–3]"));

    let _ = fs::remove_dir_all(&dir);
}
