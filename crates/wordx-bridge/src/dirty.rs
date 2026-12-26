use std::collections::HashMap;
use std::fs;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::{BridgeError, TempDirGuard};

fn find_xml_tag_end(xml: &str, start: usize) -> Option<usize> {
    let bytes = xml.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    return Some(i + 1);
                }
            }
        }
        i += 1;
    }
    None
}

fn strip_dirty_attr_from_tag(tag: &str, prefix_len: usize) -> Option<String> {
    let (inner, suffix) = if let Some(prefix) = tag.strip_suffix("/>") {
        (&prefix[prefix_len..], "/>")
    } else {
        let prefix = tag.strip_suffix('>')?;
        (&prefix[prefix_len..], ">")
    };

    let bytes = inner.as_bytes();
    let mut i = 0usize;
    let mut rebuilt = String::with_capacity(inner.len());
    let mut stripped = false;

    while i < bytes.len() {
        let ws_start = i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            if !rebuilt.is_empty() {
                rebuilt.push_str(&inner[ws_start..i]);
            }
            break;
        }

        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let attr_name = &inner[name_start..i];

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }

        let mut attr_val: Option<&str> = None;
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                attr_val = Some(&inner[val_start..i]);
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                attr_val = Some(&inner[val_start..i]);
            }
        }

        let is_dirty_true = attr_name == "w:dirty"
            && attr_val.is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");
        if is_dirty_true {
            stripped = true;
        } else {
            rebuilt.push_str(&inner[ws_start..i]);
        }
    }

    if !stripped {
        return None;
    }

    let mut out = String::with_capacity(prefix_len + rebuilt.len() + suffix.len());
    out.push_str(&tag[..prefix_len]);
    out.push_str(&rebuilt);
    out.push_str(suffix);
    Some(out)
}

pub(crate) fn strip_dirty_fields_xml(xml: &str) -> Option<String> {
    if !xml.contains("w:dirty") {
        return None;
    }
    let bytes = xml.as_bytes();
    let mut out = String::with_capacity(xml.len());
    let mut last_copy = 0usize;
    let mut modified = false;
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if xml[i..].starts_with("<!--") {
            if let Some(end) = xml[i + 4..].find("-->") {
                i = i + 4 + end + 3;
                continue;
            }
            break;
        }
        if xml[i..].starts_with("<![CDATA[") {
            if let Some(end) = xml[i + 9..].find("]]>") {
                i = i + 9 + end + 3;
                continue;
            }
            break;
        }

        let tag_prefix_len = if xml[i..].starts_with("<w:fldChar")
            && bytes
                .get(i + "<w:fldChar".len())
                .is_some_and(u8::is_ascii_whitespace)
        {
            "<w:fldChar".len()
        } else if xml[i..].starts_with("<w:fldSimple")
            && bytes
                .get(i + "<w:fldSimple".len())
                .is_some_and(u8::is_ascii_whitespace)
        {
            "<w:fldSimple".len()
        } else {
            i += 1;
            continue;
        };

        let Some(tag_end) = find_xml_tag_end(xml, i + tag_prefix_len) else {
            break;
        };
        let tag = &xml[i..tag_end];
        if let Some(stripped_tag) = strip_dirty_attr_from_tag(tag, tag_prefix_len) {
            out.push_str(&xml[last_copy..i]);
            out.push_str(&stripped_tag);
            last_copy = tag_end;
            modified = true;
        }
        i = tag_end;
    }

    if !modified {
        return None;
    }
    out.push_str(&xml[last_copy..]);
    Some(out)
}

fn find_closing_update_fields_end(xml: &str, start: usize) -> Option<usize> {
    const CLOSE_PREFIX: &str = "</w:updateFields";
    let bytes = xml.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if xml[i..].starts_with("<!--") {
            if let Some(end) = xml[i + 4..].find("-->") {
                i = i + 4 + end + 3;
                continue;
            }
            return None;
        }
        if xml[i..].starts_with("<![CDATA[") {
            if let Some(end) = xml[i + 9..].find("]]>") {
                i = i + 9 + end + 3;
                continue;
            }
            return None;
        }
        if xml[i..].starts_with(CLOSE_PREFIX) {
            let mut j = i + CLOSE_PREFIX.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j) == Some(&b'>') {
                return Some(j + 1);
            }
        }
        i += 1;
    }
    None
}

pub(crate) fn strip_update_fields_xml(xml: &str) -> Option<String> {
    if !xml.contains("w:updateFields") {
        return None;
    }
    let bytes = xml.as_bytes();
    let mut out = String::with_capacity(xml.len());
    let mut last_copy = 0usize;
    let mut modified = false;
    let mut i = 0usize;
    let tag_prefix = "<w:updateFields";

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if xml[i..].starts_with("<!--") {
            if let Some(end) = xml[i + 4..].find("-->") {
                i = i + 4 + end + 3;
                continue;
            }
            break;
        }
        if xml[i..].starts_with("<![CDATA[") {
            if let Some(end) = xml[i + 9..].find("]]>") {
                i = i + 9 + end + 3;
                continue;
            }
            break;
        }

        if xml[i..].starts_with(tag_prefix)
            && bytes
                .get(i + tag_prefix.len())
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
        {
            let Some(tag_end) = find_xml_tag_end(xml, i + tag_prefix.len()) else {
                break;
            };
            let remove_end = if xml[i..tag_end].ends_with("/>") {
                tag_end
            } else if let Some(close_end) = find_closing_update_fields_end(xml, tag_end) {
                close_end
            } else {
                tag_end
            };
            out.push_str(&xml[last_copy..i]);
            last_copy = remove_end;
            modified = true;
            i = remove_end;
            continue;
        }

        i += 1;
    }

    if !modified {
        return None;
    }
    out.push_str(&xml[last_copy..]);
    Some(out)
}

fn is_word_story_xml(norm_path: &str) -> bool {
    if !norm_path.ends_with(".xml") {
        return false;
    }
    let Some(rel) = norm_path.strip_prefix("word/") else {
        return false;
    };
    let file_name = rel.strip_prefix("glossary/").unwrap_or(rel);
    if file_name.contains('/') {
        return false;
    }
    file_name.starts_with("document")
        || file_name == "footnotes.xml"
        || file_name == "endnotes.xml"
        || file_name.starts_with("header")
        || file_name.starts_with("footer")
        || file_name.starts_with("comments")
}

// Raw ZIP writer for staging field-safe temporary copies in a private TempDirGuard directory
// (never mutates or overwrites user document targets, which go through wordx-pkg).
#[allow(clippy::disallowed_methods)]
fn new_raw_zip_writer<W: Write + std::io::Seek>(inner: W) -> ZipWriter<W> {
    ZipWriter::new(inner)
}

/// Preflights `src_path` in read-only mode; returns `Ok(None)` with zero temp-disk
/// writes when no `w:dirty` or `<w:updateFields .../>` attributes exist. Otherwise
/// copies `src_path` into a `TempDirGuard`-managed staged `.docx` with those triggers
/// stripped, raw-copying all untouched ZIP entries without mutating `src_path`.
pub(crate) fn stage_docx_without_dirty_fields(
    src_path: &Path,
) -> Result<Option<(TempDirGuard, PathBuf)>, BridgeError> {
    let file = fs::File::open(src_path)?;
    let mut archive = ZipArchive::new(BufReader::new(file)).map_err(|e| {
        BridgeError::Automation(format!(
            "failed to open docx archive '{}': {e}",
            src_path.display()
        ))
    })?;
    let zip_err = |e: zip::result::ZipError| {
        BridgeError::Automation(format!(
            "failed to stage docx archive '{}': {e}",
            src_path.display()
        ))
    };

    let mut rewritten: HashMap<usize, (String, CompressionMethod, String)> = HashMap::new();
    for i in 0..archive.len() {
        let raw_file = archive.by_index_raw(i).map_err(zip_err)?;
        let raw_name = raw_file.name().map_err(zip_err)?.to_string();
        let norm = raw_name.replace('\\', "/");
        let norm_trimmed = norm.trim_start_matches('/');
        let is_settings = norm_trimmed == "word/settings.xml";
        let is_story = !is_settings && is_word_story_xml(norm_trimmed);
        if !(is_settings || is_story) {
            continue;
        }
        let orig_compression = raw_file.compression();
        drop(raw_file);

        let mut entry = archive.by_index(i).map_err(zip_err)?;
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        drop(entry);

        let updated = if let Ok(text) = std::str::from_utf8(&bytes) {
            if is_settings {
                strip_update_fields_xml(text)
            } else {
                strip_dirty_fields_xml(text)
            }
        } else {
            None
        };
        if let Some(updated_xml) = updated {
            rewritten.insert(i, (raw_name, orig_compression, updated_xml));
        }
    }

    if rewritten.is_empty() {
        return Ok(None);
    }

    let guard = TempDirGuard::create_unique("wordx-bridge-stage")?;

    let file_name = src_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("staged.docx");
    let staged_path = guard.path().join(file_name);

    let out_file = fs::File::create(&staged_path)?;
    let mut writer = new_raw_zip_writer(BufWriter::new(out_file));

    for i in 0..archive.len() {
        if let Some((raw_name, orig_compression, updated_xml)) = rewritten.remove(&i) {
            let method = match orig_compression {
                CompressionMethod::Stored => CompressionMethod::Stored,
                _ => CompressionMethod::Deflated,
            };
            let opts = SimpleFileOptions::default().compression_method(method);
            writer.start_file(&raw_name, opts).map_err(zip_err)?;
            writer.write_all(updated_xml.as_bytes())?;
        } else {
            let raw_file = archive.by_index_raw(i).map_err(zip_err)?;
            writer.raw_copy_file(raw_file).map_err(zip_err)?;
        }
    }

    writer.finish().map_err(zip_err)?;
    Ok(Some((guard, staged_path)))
}

#[cfg(test)]
pub(crate) fn write_test_docx(path: &Path, entries: &[(&str, CompressionMethod, &[u8])]) {
    let file = fs::File::create(path).unwrap();
    let mut writer = new_raw_zip_writer(file);
    for &(name, method, data) in entries {
        let opts = SimpleFileOptions::default().compression_method(method);
        writer.start_file(name, opts).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap();
}

#[cfg(test)]
pub(crate) fn assert_skips_staging_for_clean_docx(prefix: &str) {
    let src_guard = TempDirGuard::create_unique(prefix).unwrap();
    let src_docx = src_guard.path().join("clean.docx");
    write_test_docx(
        &src_docx,
        &[
            (
                "word/document.xml",
                CompressionMethod::Deflated,
                br#"<w:document><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>"#,
            ),
            (
                "word/settings.xml",
                CompressionMethod::Deflated,
                br#"<w:settings><w:zoom w:percent="100"/></w:settings>"#,
            ),
            (
                "word/media/image1.png",
                CompressionMethod::Stored,
                b"\x89PNG\r\n\x1a\nCLEAN",
            ),
        ],
    );

    assert!(
        stage_docx_without_dirty_fields(&src_docx)
            .unwrap()
            .is_none()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_update_fields_xml_handles_whitespace_before_closing_angle_bracket() {
        let with_space =
            r#"<w:settings><w:updateFields w:val="1" ></w:updateFields ></w:settings>"#;
        assert_eq!(
            strip_update_fields_xml(with_space).as_deref(),
            Some("<w:settings></w:settings>")
        );

        let with_newline_and_tab = "<w:settings><w:zoom w:percent=\"100\"/><w:updateFields w:val=\"true\"\n\t></w:updateFields\n\t></w:settings>";
        assert_eq!(
            strip_update_fields_xml(with_newline_and_tab).as_deref(),
            Some(r#"<w:settings><w:zoom w:percent="100"/></w:settings>"#)
        );

        let with_comment_between = r#"<w:settings><w:updateFields w:val="1"><!-- </w:updateFields> --></w:updateFields ></w:settings>"#;
        assert_eq!(
            strip_update_fields_xml(with_comment_between).as_deref(),
            Some("<w:settings></w:settings>")
        );

        let unrelated_suffix =
            r#"<w:settings><w:updateFieldsExtra w:val="1"></w:updateFieldsExtra></w:settings>"#;
        assert_eq!(strip_update_fields_xml(unrelated_suffix), None);

        let self_closing_ws = r#"<w:settings><w:updateFields w:val="true" /></w:settings>"#;
        assert_eq!(
            strip_update_fields_xml(self_closing_ws).as_deref(),
            Some("<w:settings></w:settings>")
        );
    }
}
