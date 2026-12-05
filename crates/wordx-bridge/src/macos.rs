use std::collections::HashMap;
use std::fs;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::{
    BridgeError, FieldSyncBridgeReport, PageLine, WordBridge, absolutize_path,
    export_pdf_libreoffice, move_file_cross_fs, run_command_with_timeout, sanitize_locate_query,
    truncate_at_word_or_char_boundary,
};

pub struct MacOsWordBridge;

const OSASCRIPT_TIMEOUT_SECS: u64 = 15;
const APPLE_EVENT_1708_RETRY_CHARS: usize = 32;

fn escape_applescript(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            '\r' => out.push_str(r"\r"),
            '\n' => out.push_str(r"\n"),
            '\t' => out.push_str(r"\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn lock_file_path(doc_path: &Path) -> Option<PathBuf> {
    let parent = doc_path.parent()?;
    let name = doc_path.file_name()?.to_str()?;
    Some(parent.join(format!("~${name}")))
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.0.exists() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

static STAGED_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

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

fn strip_dirty_fields_xml(xml: &str) -> Option<String> {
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

fn strip_update_fields_xml(xml: &str) -> Option<String> {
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
            } else if let Some(rel_close) = xml[tag_end..].find("</w:updateFields>") {
                tag_end + rel_close + "</w:updateFields>".len()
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

/// Preflights `src_path` in read-only mode; returns `Ok(None)` with zero temp-disk
/// writes when no `w:dirty` or `<w:updateFields .../>` attributes exist. Otherwise
/// copies `src_path` into a `TempDirGuard`-managed staged `.docx` with those triggers
/// stripped, raw-copying all untouched ZIP entries without mutating `src_path`.
fn stage_docx_without_dirty_fields(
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

    let seq = STAGED_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stage_dir = std::env::temp_dir().join(format!(
        "wordx-bridge-stage-{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&stage_dir)?;
    let guard = TempDirGuard(stage_dir.clone());

    let file_name = src_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("staged.docx");
    let staged_path = stage_dir.join(file_name);

    let out_file = fs::File::create(&staged_path)?;
    let mut writer = ZipWriter::new(BufWriter::new(out_file));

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

fn run_osascript(script: &str) -> Result<Output, BridgeError> {
    run_osascript_with_timeout(script, Duration::from_secs(OSASCRIPT_TIMEOUT_SECS + 2))
}

fn run_osascript_with_timeout(script: &str, timeout: Duration) -> Result<Output, BridgeError> {
    let mut cmd = Command::new("osascript");
    cmd.args(["-e", script]);
    run_command_with_timeout(cmd, timeout)
}

fn launch_services_open(abs_path: &Path) -> Result<(), BridgeError> {
    let mut cmd = Command::new("open");
    cmd.args(["-a", "Microsoft Word"]).arg(abs_path);
    let out = run_command_with_timeout(cmd, Duration::from_secs(OSASCRIPT_TIMEOUT_SECS))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(BridgeError::Automation(format!(
            "LaunchServices failed to open '{}' in Microsoft Word: {stderr}",
            abs_path.display()
        )));
    }
    Ok(())
}

/// Generates an AppleScript block that sets `targetDoc` by matching `full name`
/// (POSIX path comparison) first, then folder+name, avoiding basename collisions.
fn applescript_find_doc_block(abs_path: &Path, raw_abs: &Path, doc_name: &str) -> String {
    let escaped_p1 = escape_applescript(&abs_path.display().to_string());
    let escaped_p2 = escape_applescript(&raw_abs.display().to_string());
    let escaped_name = escape_applescript(doc_name);
    format!(
        r#"        set targetDoc to missing value
        set targetPosix1 to "{escaped_p1}"
        set targetPosix2 to "{escaped_p2}"
        set targetName to "{escaped_name}"
        set docCount to (count of documents)
        repeat with i from 1 to docCount
            set d to document i
            set fnText to ""
            try
                set fnText to (full name of d) as text
            end try
            set fnPosix to ""
            if fnText is not "" then
                try
                    set fnPosix to POSIX path of (fnText as alias)
                on error
                    if fnText starts with "/" then
                        set fnPosix to fnText
                    end if
                end try
            end if
            if fnPosix is not "" then
                if fnPosix is targetPosix1 or fnPosix is targetPosix2 then
                    set targetDoc to d
                    exit repeat
                end if
            else if fnText is targetPosix1 or fnText is targetPosix2 then
                set targetDoc to d
                exit repeat
            end if
        end repeat
        if targetDoc is missing value then
            repeat with i from 1 to docCount
                set d to document i
                set dName to ""
                set dPath to ""
                set fnText to ""
                try
                    set dName to (name of d) as text
                end try
                try
                    set dPath to (path of d) as text
                end try
                try
                    set fnText to (full name of d) as text
                end try
                if dName is targetName then
                    if dPath is "" and (fnText is "" or fnText is targetName) then
                        set targetDoc to d
                        exit repeat
                    end if
                    if dPath is not "" then
                        set joinedPosix to dPath & "/" & dName
                        set joinedHfs to dPath & ":" & dName
                        if joinedPosix is targetPosix1 or joinedPosix is targetPosix2 or fnText is targetPosix1 or fnText is targetPosix2 then
                            set targetDoc to d
                            exit repeat
                        end if
                        try
                            set resolvedPosix to POSIX path of (joinedHfs as alias)
                            if resolvedPosix is targetPosix1 or resolvedPosix is targetPosix2 then
                                set targetDoc to d
                                exit repeat
                            end if
                        end try
                    end if
                end if
            end repeat
        end if"#
    )
}

fn word_container_tmp_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let candidate = PathBuf::from(home).join("Library/Containers/com.microsoft.Word/Data/tmp");
    if candidate.is_dir() {
        Some(candidate)
    } else {
        None
    }
}

fn build_pdf_temp_candidates(doc_path: &Path, out_pdf: &Path) -> Vec<PathBuf> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!("wordx-tmp-{}-{nanos}.pdf", std::process::id());
    let mut dirs = Vec::new();
    if let Some(parent) = out_pdf.parent().filter(|p| !p.as_os_str().is_empty()) {
        dirs.push(absolutize_path(parent));
    }
    if let Some(parent) = doc_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let abs = absolutize_path(parent);
        if !dirs.contains(&abs) {
            dirs.push(abs);
        }
    }
    if let Some(container_tmp) = word_container_tmp_dir()
        && !dirs.contains(&container_tmp)
    {
        dirs.push(container_tmp);
    }
    dirs.into_iter().map(|d| d.join(&tmp_name)).collect()
}

fn wait_until_doc_open(abs: &Path, raw_abs: &Path, doc_name: &str, max_wait: Duration) -> bool {
    let find_block = applescript_find_doc_block(abs, raw_abs, doc_name);
    let probe = format!(
        r#"with timeout of {OSASCRIPT_TIMEOUT_SECS} seconds
    tell application "Microsoft Word"
        try
{find_block}
            if targetDoc is missing value then
                return "NO"
            else
                return "YES"
            end if
        on error
            return "NO"
        end try
    end tell
end timeout"#
    );
    let deadline = Instant::now() + max_wait;
    while Instant::now() < deadline {
        if let Ok(out) = run_osascript(&probe)
            && String::from_utf8_lossy(&out.stdout).trim() == "YES"
        {
            return true;
        }
        thread::sleep(Duration::from_millis(150));
    }
    false
}

fn build_save_and_close_script(abs: &Path, raw_abs: &Path, doc_name: &str) -> String {
    let find_block = applescript_find_doc_block(abs, raw_abs, doc_name);
    format!(
        r#"with timeout of {OSASCRIPT_TIMEOUT_SECS} seconds
    tell application "Microsoft Word"
        try
{find_block}
            if targetDoc is not missing value then
                set docSaved to false
                try
                    if (saved of targetDoc) is true then
                        set docSaved to true
                    end if
                on error
                    set docSaved to false
                end try
                if docSaved is false then
                    save targetDoc
                    close targetDoc saving yes
                else
                    close targetDoc saving no
                end if
                return "CLOSED"
            else
                return "NOT_OPEN"
            end if
        on error errMsg
            return "ERR:" & errMsg
        end try
    end tell
end timeout"#
    )
}

fn parse_save_and_close_output(
    status_ok: bool,
    stdout: &str,
    stderr: &str,
) -> Result<bool, BridgeError> {
    let stdout = stdout.trim();
    let stderr = stderr.trim();
    if !status_ok {
        let detail = if !stderr.is_empty() {
            if stderr.contains("-1743") {
                format!(
                    "osascript save_and_close failed (macOS Automation/TCC permission denied: {stderr}). Grant Automation permission for Microsoft Word in System Settings > Privacy & Security > Automation."
                )
            } else {
                format!("osascript save_and_close failed: {stderr}")
            }
        } else if let Some(err) = stdout.strip_prefix("ERR:") {
            err.trim().to_string()
        } else if !stdout.is_empty() {
            format!("osascript save_and_close failed: {stdout}")
        } else {
            "osascript save_and_close failed with non-zero exit status and empty output".to_string()
        };
        return Err(BridgeError::Automation(detail));
    }
    if let Some(err) = stdout.strip_prefix("ERR:") {
        return Err(BridgeError::Automation(err.trim().to_string()));
    }
    match stdout {
        "CLOSED" => Ok(true),
        "NOT_OPEN" => Ok(false),
        _ => Err(BridgeError::Automation(format!(
            "unexpected osascript save_and_close output: {stdout}"
        ))),
    }
}

struct LocateTarget {
    was_already_open: bool,
    target_abs: PathBuf,
    target_raw: PathBuf,
    target_name: String,
    _staged_guard: Option<TempDirGuard>,
}

fn prepare_locate_target(
    bridge: &MacOsWordBridge,
    doc_path: &Path,
) -> Result<LocateTarget, BridgeError> {
    let raw_abs = absolutize_path(doc_path);
    let abs = fs::canonicalize(&raw_abs).unwrap_or_else(|_| raw_abs.clone());
    let doc_name = abs
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?
        .to_string();

    // Open a staged field-safe copy via LaunchServices if Word isn't running or doesn't have it open.
    let was_already_open = bridge.is_live()
        && wait_until_doc_open(&abs, &raw_abs, &doc_name, Duration::from_millis(400));
    let mut staged_guard: Option<TempDirGuard> = None;
    let (target_abs, target_raw, target_name) = if was_already_open {
        (abs, raw_abs, doc_name)
    } else {
        if !abs.exists() {
            return Err(BridgeError::InvalidPath(doc_path.display().to_string()));
        }
        match stage_docx_without_dirty_fields(&abs)? {
            Some((guard, staged_path)) => {
                staged_guard = Some(guard);
                let staged_abs =
                    fs::canonicalize(&staged_path).unwrap_or_else(|_| staged_path.clone());
                let staged_name = staged_abs
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&doc_name)
                    .to_string();
                launch_services_open(&staged_abs)?;
                let _ = wait_until_doc_open(
                    &staged_abs,
                    &staged_path,
                    &staged_name,
                    Duration::from_secs(4),
                );
                (staged_abs, staged_path, staged_name)
            }
            None => {
                launch_services_open(&abs)?;
                let _ = wait_until_doc_open(&abs, &raw_abs, &doc_name, Duration::from_secs(4));
                (abs, raw_abs, doc_name)
            }
        }
    };

    Ok(LocateTarget {
        was_already_open,
        target_abs,
        target_raw,
        target_name,
        _staged_guard: staged_guard,
    })
}

pub(crate) fn is_apple_event_1708_error(msg: &str) -> bool {
    msg.contains("-1708")
        || msg.contains("doesn't understand")
        || msg.contains("doesn\u{2019}t understand")
        || msg.contains("不理解")
}

pub(crate) fn shorten_for_1708_retry(sanitized: &str) -> String {
    if sanitized.chars().count() <= APPLE_EVENT_1708_RETRY_CHARS
        && sanitized.encode_utf16().count() <= APPLE_EVENT_1708_RETRY_CHARS
    {
        return sanitized.to_string();
    }
    truncate_at_word_or_char_boundary(sanitized, APPLE_EVENT_1708_RETRY_CHARS)
}

pub(crate) fn format_apple_event_1708_error(detail: &str, phrase: &str) -> String {
    let preview: String = phrase.chars().take(48).collect();
    let ellipsis = if phrase.chars().count() > 48 {
        "..."
    } else {
        ""
    };
    format!(
        "Microsoft Word rejected AppleEvent `execute find` (-1708) even after retrying on a fresh range with a shorter literal sub-phrase for '{preview}{ellipsis}': {}. Save/focus the document in Microsoft Word (or close it so wordx can open a clean session) or retry with a shorter plain-text `--query` away from complex field boundaries.",
        detail.trim()
    )
}

pub(crate) fn build_locate_phrase_script(
    target_abs: &Path,
    target_raw: &Path,
    target_name: &str,
    phrase: &str,
    was_already_open: bool,
) -> String {
    let find_block = applescript_find_doc_block(target_abs, target_raw, target_name);
    let was_open_flag = if was_already_open { "true" } else { "false" };
    let sanitized = sanitize_locate_query(phrase);
    let escaped_phrase = escape_applescript(&sanitized);
    format!(
        r#"with timeout of {OSASCRIPT_TIMEOUT_SECS} seconds
    tell application "Microsoft Word"
        try
{find_block}
            if targetDoc is missing value then
                return "ERR:document not open in Microsoft Word"
            end if
            set origRange to missing value
            if {was_open_flag} then
                try
                    set origRange to text object of selection
                end try
            end if
            set wasFound to false
            tell targetDoc
                set myRange to create range start 0 end 0
                set myFind to find object of myRange
                clear formatting myFind
                set match wildcards of myFind to false
                set match case of myFind to false
                set match whole word of myFind to false
                set match sounds like of myFind to false
                set match all word forms of myFind to false
                set format of myFind to false
                set forward of myFind to true
                set wrap of myFind to find stop
                set content of myFind to "{escaped_phrase}"
                execute find myFind
                if (found of myFind) is false then
                    set wasFound to false
                else if (found of myFind) is true then
                    set wasFound to true
                    select myRange
                end if
            end tell
            if wasFound is false then
                set outVal to "NOT_FOUND"
            else
                set sel to missing value
                try
                    set sel to selection of (active window of targetDoc)
                on error
                    set sel to selection
                end try
                if sel is missing value then
                    set sel to selection
                end if
                set pageNum to (get selection information sel information type active end adjusted page number)
                set lineNum to (get selection information sel information type first character line number)
                set outVal to (pageNum as string) & "," & (lineNum as string)
                if origRange is not missing value then
                    try
                        select origRange
                    end try
                end if
            end if
            if not {was_open_flag} then
                close targetDoc saving no
            end if
            return outVal
        on error errMsg number errNum
            if not {was_open_flag} then
                try
                    close targetDoc saving no
                end try
            end if
            return "ERR:" & (errNum as string) & ":" & errMsg
        end try
    end tell
end timeout"#
    )
}

pub(crate) fn parse_locate_phrase_output(
    status_ok: bool,
    stdout: &str,
    stderr: &str,
) -> Result<Option<PageLine>, BridgeError> {
    let stdout = stdout.trim();
    let stderr = stderr.trim();
    if !status_ok {
        let detail = if !stderr.is_empty() {
            stderr
        } else if let Some(err) = stdout.strip_prefix("ERR:") {
            err.trim()
        } else if !stdout.is_empty() {
            stdout
        } else {
            "osascript locate_phrase failed with non-zero exit status"
        };
        return Err(BridgeError::Automation(detail.to_string()));
    }
    if let Some(err) = stdout.strip_prefix("ERR:") {
        return Err(BridgeError::Automation(err.trim().to_string()));
    }
    if stdout == "NOT_FOUND" {
        return Ok(None);
    }
    let parts: Vec<&str> = stdout.split(',').collect();
    if parts.len() == 2
        && let (Ok(page), Ok(line)) = (parts[0].trim().parse(), parts[1].trim().parse())
    {
        return Ok(Some(PageLine { page, line }));
    }
    Err(BridgeError::Automation(format!(
        "unexpected osascript locate output: {stdout}"
    )))
}

pub(crate) fn build_locate_phrases_script(
    target_abs: &Path,
    target_raw: &Path,
    target_name: &str,
    phrases: &[&str],
    was_already_open: bool,
) -> String {
    let find_block = applescript_find_doc_block(target_abs, target_raw, target_name);
    let was_open_flag = if was_already_open { "true" } else { "false" };
    let timeout_secs = (OSASCRIPT_TIMEOUT_SECS + (phrases.len() as u64).saturating_mul(2)).min(120);
    let query_items: Vec<String> = phrases
        .iter()
        .map(|p| {
            let s = sanitize_locate_query(p);
            format!("\"{}\"", escape_applescript(&s))
        })
        .collect();
    let retry_items: Vec<String> = phrases
        .iter()
        .map(|p| {
            let s = sanitize_locate_query(p);
            let r = shorten_for_1708_retry(&s);
            format!("\"{}\"", escape_applescript(&r))
        })
        .collect();
    let queries_lit = query_items.join(", ");
    let retries_lit = retry_items.join(", ");

    format!(
        r#"with timeout of {timeout_secs} seconds
    tell application "Microsoft Word"
        try
{find_block}
            if targetDoc is missing value then
                return "ERR:document not open in Microsoft Word"
            end if
            set origRange to missing value
            if {was_open_flag} then
                try
                    set origRange to text object of selection
                end try
            end if
            set queryList to {{{queries_lit}}}
            set retryList to {{{retries_lit}}}
            set anyHit to false
            set outLines to ""
            repeat with qIdx from 1 to (count of queryList)
                set qText to item qIdx of queryList
                set rText to item qIdx of retryList
                if qText is "" then
                    set lineOut to (qIdx as string) & ":NOT_FOUND"
                else
                    set lineOut to ""
                    set qAttempt to 1
                    set qNeedle to qText
                    repeat while qAttempt <= 2
                        try
                            set wasFound to false
                            tell targetDoc
                                set myRange to create range start 0 end 0
                                set myFind to find object of myRange
                                clear formatting myFind
                                set match wildcards of myFind to false
                                set match case of myFind to false
                                set match whole word of myFind to false
                                set match sounds like of myFind to false
                                set match all word forms of myFind to false
                                set format of myFind to false
                                set forward of myFind to true
                                set wrap of myFind to find stop
                                set content of myFind to qNeedle
                                execute find myFind
                                if (found of myFind) is false then
                                    set wasFound to false
                                else if (found of myFind) is true then
                                    set wasFound to true
                                    select myRange
                                end if
                            end tell
                            if wasFound is false then
                                set lineOut to (qIdx as string) & ":NOT_FOUND"
                            else
                                set anyHit to true
                                set sel to missing value
                                try
                                    set sel to selection of (active window of targetDoc)
                                on error
                                    set sel to selection
                                end try
                                if sel is missing value then
                                    set sel to selection
                                end if
                                set pageNum to (get selection information sel information type active end adjusted page number)
                                set lineNum to (get selection information sel information type first character line number)
                                set lineOut to (qIdx as string) & ":FOUND:" & (pageNum as string) & "," & (lineNum as string)
                            end if
                            exit repeat
                        on error errMsg number errNum
                            if qAttempt is 1 and (errNum is -1708 or errMsg contains "doesn't understand" or errMsg contains "doesn’t understand" or errMsg contains "不理解") then
                                set qAttempt to 2
                                set qNeedle to rText
                                delay 0.15
                            else
                                set lineOut to (qIdx as string) & ":ERR:" & (errNum as string) & ":" & errMsg
                                exit repeat
                            end if
                        end try
                    end repeat
                end if
                if outLines is "" then
                    set outLines to lineOut
                else
                    set outLines to outLines & linefeed & lineOut
                end if
            end repeat
            if anyHit and origRange is not missing value then
                try
                    select origRange
                end try
            end if
            if not {was_open_flag} then
                close targetDoc saving no
            end if
            return outLines
        on error errMsg number errNum
            if not {was_open_flag} then
                try
                    close targetDoc saving no
                end try
            end if
            return "ERR:" & (errNum as string) & ":" & errMsg
        end try
    end tell
end timeout"#
    )
}

pub(crate) fn parse_locate_phrases_output(
    status_ok: bool,
    stdout: &str,
    stderr: &str,
    phrases: &[&str],
) -> Result<Vec<Option<PageLine>>, BridgeError> {
    let stdout = stdout.trim();
    let stderr = stderr.trim();
    if !status_ok {
        let detail = if !stderr.is_empty() {
            stderr
        } else if let Some(err) = stdout.strip_prefix("ERR:") {
            err.trim()
        } else if !stdout.is_empty() {
            stdout
        } else {
            "osascript locate_phrases failed with non-zero exit status"
        };
        return Err(BridgeError::Automation(detail.to_string()));
    }
    if let Some(err) = stdout.strip_prefix("ERR:") {
        let trimmed = err.trim();
        if is_apple_event_1708_error(trimmed) {
            let first = phrases.first().copied().unwrap_or("");
            return Err(BridgeError::Automation(format_apple_event_1708_error(
                trimmed, first,
            )));
        }
        return Err(BridgeError::Automation(trimmed.to_string()));
    }

    let count = phrases.len();
    let mut out = vec![None; count];
    let mut seen = vec![false; count];
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((idx_raw, rest)) = line.split_once(':') else {
            return Err(BridgeError::Automation(format!(
                "unexpected osascript locate_phrases line: {line}"
            )));
        };
        let idx_1based: usize = idx_raw.trim().parse().map_err(|_| {
            BridgeError::Automation(format!("invalid osascript locate_phrases index: {line}"))
        })?;
        if idx_1based == 0 || idx_1based > count {
            return Err(BridgeError::Automation(format!(
                "out-of-range osascript locate_phrases index {idx_1based} (expected 1..={count})"
            )));
        }
        let idx = idx_1based - 1;
        if rest == "NOT_FOUND" {
            out[idx] = None;
            seen[idx] = true;
        } else if let Some(coords) = rest.strip_prefix("FOUND:") {
            let parts: Vec<&str> = coords.split(',').collect();
            if parts.len() == 2
                && let (Ok(page), Ok(line_num)) = (parts[0].trim().parse(), parts[1].trim().parse())
            {
                out[idx] = Some(PageLine {
                    page,
                    line: line_num,
                });
                seen[idx] = true;
            } else {
                return Err(BridgeError::Automation(format!(
                    "unexpected osascript locate_phrases coordinates: {line}"
                )));
            }
        } else if let Some(err_detail) = rest.strip_prefix("ERR:") {
            let trimmed_err = err_detail.trim();
            if is_apple_event_1708_error(trimmed_err) {
                return Err(BridgeError::Automation(format_apple_event_1708_error(
                    trimmed_err,
                    phrases[idx],
                )));
            }
            return Err(BridgeError::Automation(trimmed_err.to_string()));
        } else {
            return Err(BridgeError::Automation(format!(
                "unexpected osascript locate_phrases output: {line}"
            )));
        }
    }

    if seen.iter().any(|&s| !s) {
        return Err(BridgeError::Automation(format!(
            "incomplete osascript locate_phrases output (got {} of {count} results): {stdout}",
            seen.iter().filter(|&&s| s).count()
        )));
    }
    Ok(out)
}

impl WordBridge for MacOsWordBridge {
    fn is_live(&self) -> bool {
        let out = Command::new("pgrep")
            .args(["-x", "Microsoft Word"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        matches!(out, Ok(st) if st.success())
    }

    fn save_and_close(&self, doc_path: &Path) -> Result<bool, BridgeError> {
        if !self.is_live() {
            return Ok(false);
        }
        let raw_abs = absolutize_path(doc_path);
        let abs = fs::canonicalize(&raw_abs).unwrap_or_else(|_| raw_abs.clone());
        let doc_name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?;
        let script = build_save_and_close_script(&abs, &raw_abs, doc_name);

        let out = run_osascript(&script)?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let was_open = parse_save_and_close_output(out.status.success(), &stdout, &stderr)?;
        if was_open {
            if let Some(lock) = lock_file_path(doc_path) {
                let deadline = Instant::now() + Duration::from_secs(3);
                while lock.exists() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(100));
                }
            }
            thread::sleep(Duration::from_millis(400));
        }
        Ok(was_open)
    }

    fn reopen(&self, doc_path: &Path) -> Result<(), BridgeError> {
        let raw_abs = absolutize_path(doc_path);
        let abs = fs::canonicalize(&raw_abs).unwrap_or(raw_abs);
        launch_services_open(&abs)
    }

    fn locate_phrase(
        &self,
        doc_path: &Path,
        phrase: &str,
    ) -> Result<Option<PageLine>, BridgeError> {
        let sanitized = sanitize_locate_query(phrase);
        if sanitized.is_empty() {
            return Ok(None);
        }
        let target = prepare_locate_target(self, doc_path)?;
        let script = build_locate_phrase_script(
            &target.target_abs,
            &target.target_raw,
            &target.target_name,
            &sanitized,
            target.was_already_open,
        );
        let out = run_osascript(&script)?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        match parse_locate_phrase_output(out.status.success(), &stdout, &stderr) {
            Err(BridgeError::Automation(ref err)) if is_apple_event_1708_error(err) => {
                let retry_phrase = shorten_for_1708_retry(&sanitized);
                thread::sleep(Duration::from_millis(150));
                if !target.was_already_open {
                    launch_services_open(&target.target_abs)?;
                    let _ = wait_until_doc_open(
                        &target.target_abs,
                        &target.target_raw,
                        &target.target_name,
                        Duration::from_secs(4),
                    );
                }
                let retry_script = build_locate_phrase_script(
                    &target.target_abs,
                    &target.target_raw,
                    &target.target_name,
                    &retry_phrase,
                    target.was_already_open,
                );
                let retry_out = run_osascript(&retry_script)?;
                let retry_stdout = String::from_utf8_lossy(&retry_out.stdout);
                let retry_stderr = String::from_utf8_lossy(&retry_out.stderr);
                match parse_locate_phrase_output(
                    retry_out.status.success(),
                    &retry_stdout,
                    &retry_stderr,
                ) {
                    Err(BridgeError::Automation(err2)) if is_apple_event_1708_error(&err2) => Err(
                        BridgeError::Automation(format_apple_event_1708_error(&err2, &sanitized)),
                    ),
                    other => other,
                }
            }
            other => other,
        }
    }

    fn locate_phrases(
        &self,
        doc_path: &Path,
        phrases: &[&str],
    ) -> Result<Vec<Option<PageLine>>, BridgeError> {
        if phrases.is_empty() {
            return Ok(Vec::new());
        }
        let sanitized: Vec<String> = phrases.iter().map(|p| sanitize_locate_query(p)).collect();
        if sanitized.iter().all(|s| s.is_empty()) {
            return Ok(vec![None; phrases.len()]);
        }
        let target = prepare_locate_target(self, doc_path)?;
        let script = build_locate_phrases_script(
            &target.target_abs,
            &target.target_raw,
            &target.target_name,
            phrases,
            target.was_already_open,
        );
        let timeout_secs =
            (OSASCRIPT_TIMEOUT_SECS + (phrases.len() as u64).saturating_mul(2)).min(120);
        let out = run_osascript_with_timeout(&script, Duration::from_secs(timeout_secs + 2))?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        parse_locate_phrases_output(out.status.success(), &stdout, &stderr, phrases)
    }

    fn export_pdf(&self, doc_path: &Path, out_pdf: &Path) -> Result<(), BridgeError> {
        if !doc_path.exists() {
            return Err(BridgeError::InvalidPath(doc_path.display().to_string()));
        }
        if let Some(parent) = out_pdf.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let mut word_err: Option<String> = None;
        let word_available =
            self.is_live() || Path::new("/Applications/Microsoft Word.app").exists();

        if word_available {
            let raw_abs = absolutize_path(doc_path);
            let abs_doc = fs::canonicalize(&raw_abs).unwrap_or_else(|_| raw_abs.clone());
            if let Some(doc_name) = abs_doc.file_name().and_then(|n| n.to_str()) {
                let was_already_open = self.is_live()
                    && wait_until_doc_open(
                        &abs_doc,
                        &raw_abs,
                        doc_name,
                        Duration::from_millis(300),
                    );
                let mut _staged_guard: Option<TempDirGuard> = None;
                let (target_abs, target_raw, target_name) = if was_already_open {
                    (abs_doc.clone(), raw_abs.clone(), doc_name.to_string())
                } else {
                    match stage_docx_without_dirty_fields(&abs_doc) {
                        Ok(Some((guard, staged_path))) => {
                            _staged_guard = Some(guard);
                            let staged_abs = fs::canonicalize(&staged_path)
                                .unwrap_or_else(|_| staged_path.clone());
                            let staged_name = staged_abs
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or(doc_name)
                                .to_string();
                            if let Err(e) = launch_services_open(&staged_abs) {
                                word_err = Some(e.to_string());
                            } else {
                                let _ = wait_until_doc_open(
                                    &staged_abs,
                                    &staged_path,
                                    &staged_name,
                                    Duration::from_secs(4),
                                );
                            }
                            (staged_abs, staged_path, staged_name)
                        }
                        Ok(None) => {
                            if let Err(e) = launch_services_open(&abs_doc) {
                                word_err = Some(e.to_string());
                            } else {
                                let _ = wait_until_doc_open(
                                    &abs_doc,
                                    &raw_abs,
                                    doc_name,
                                    Duration::from_secs(4),
                                );
                            }
                            (abs_doc.clone(), raw_abs.clone(), doc_name.to_string())
                        }
                        Err(e) => {
                            word_err = Some(e.to_string());
                            (abs_doc.clone(), raw_abs.clone(), doc_name.to_string())
                        }
                    }
                };

                if word_err.is_none() {
                    let find_block =
                        applescript_find_doc_block(&target_abs, &target_raw, &target_name);
                    let candidates = build_pdf_temp_candidates(&abs_doc, out_pdf);
                    let was_open_flag = if was_already_open { "true" } else { "false" };

                    for tmp_pdf in candidates {
                        let _guard = TempFileGuard(tmp_pdf.clone());
                        let escaped_tmp = escape_applescript(&tmp_pdf.display().to_string());
                        let script = format!(
                            r#"with timeout of {OSASCRIPT_TIMEOUT_SECS} seconds
    tell application "Microsoft Word"
        try
{find_block}
            if targetDoc is missing value then
                return "ERR:document could not be located in Microsoft Word"
            end if
            save as targetDoc file name (POSIX file "{escaped_tmp}" as text) file format format PDF
            if not {was_open_flag} then
                close targetDoc saving no
            end if
            return "OK"
        on error errMsg
            if not {was_open_flag} then
                try
                    close targetDoc saving no
                end try
            end if
            return "ERR:" & errMsg
        end try
    end tell
end timeout"#
                        );

                        match run_osascript(&script) {
                            Ok(out) => {
                                let stdout =
                                    String::from_utf8_lossy(&out.stdout).trim().to_string();
                                if out.status.success() && stdout == "OK" {
                                    if fs::metadata(&tmp_pdf).is_ok_and(|m| m.len() > 0) {
                                        move_file_cross_fs(&tmp_pdf, out_pdf)?;
                                        return Ok(());
                                    }
                                    word_err = Some(
                                        "Microsoft Word produced an empty PDF file".to_string(),
                                    );
                                } else if let Some(msg) = stdout.strip_prefix("ERR:") {
                                    word_err = Some(msg.to_string());
                                } else if !out.status.success() {
                                    word_err = Some(
                                        String::from_utf8_lossy(&out.stderr).trim().to_string(),
                                    );
                                }
                            }
                            Err(e) => {
                                word_err = Some(e.to_string());
                            }
                        }
                    }
                }
            }
        }

        match export_pdf_libreoffice(doc_path, out_pdf) {
            Ok(()) => {
                if !fs::metadata(out_pdf).is_ok_and(|m| m.len() > 0) {
                    return Err(BridgeError::Automation(format!(
                        "exported PDF '{}' is missing or empty",
                        out_pdf.display()
                    )));
                }
                Ok(())
            }
            Err(BridgeError::UnsupportedPlatform) if word_err.is_some() => {
                Err(BridgeError::Automation(format!(
                    "Microsoft Word PDF export failed ({}) and LibreOffice is unavailable. Grant Automation/Files permission for Microsoft Word in System Settings > Privacy & Security, or install LibreOffice.",
                    word_err.unwrap_or_default()
                )))
            }
            Err(e) => Err(e),
        }
    }

    fn sync_fields(&self, doc_path: &Path) -> Result<FieldSyncBridgeReport, BridgeError> {
        if !doc_path.exists() {
            return Err(BridgeError::InvalidPath(doc_path.display().to_string()));
        }
        let word_available =
            self.is_live() || Path::new("/Applications/Microsoft Word.app").exists();
        if !word_available {
            return Err(BridgeError::NotAvailable(
                "Microsoft Word is not installed or unavailable on this macOS host".to_string(),
            ));
        }

        let raw_abs = absolutize_path(doc_path);
        let abs = fs::canonicalize(&raw_abs).unwrap_or_else(|_| raw_abs.clone());
        let doc_name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?;

        let was_already_open = self.is_live()
            && wait_until_doc_open(&abs, &raw_abs, doc_name, Duration::from_millis(300));
        if !was_already_open {
            launch_services_open(&abs)?;
            let _ = wait_until_doc_open(&abs, &raw_abs, doc_name, Duration::from_secs(4));
        }

        let find_block = applescript_find_doc_block(&abs, &raw_abs, doc_name);
        let was_open_flag = if was_already_open { "true" } else { "false" };
        let script = format!(
            r#"with timeout of {OSASCRIPT_TIMEOUT_SECS} seconds
    tell application "Microsoft Word"
        try
{find_block}
            if targetDoc is missing value then
                return "ERR:document not open in Microsoft Word"
            end if
            set storiesUpdated to 0
            set fieldsUpdated to 0
            try
                set storyList to every story range of targetDoc
                repeat with sr in storyList
                    set storiesUpdated to storiesUpdated + 1
                    try
                        set fList to every field of sr
                        set fCount to (count of fList)
                        if fCount > 0 then
                            repeat with f in fList
                                update f
                                set fieldsUpdated to fieldsUpdated + 1
                            end repeat
                        end if
                    end try
                end repeat
            end try
            try
                set secList to every section of targetDoc
                repeat with s in secList
                    repeat with hKind in {{header primary, header first page, header even pages}}
                        try
                            set hdrRange to content of (get header s index hKind)
                            set fHdr to every field of hdrRange
                            if (count of fHdr) > 0 then
                                set storiesUpdated to storiesUpdated + 1
                                repeat with f in fHdr
                                    update f
                                    set fieldsUpdated to fieldsUpdated + 1
                                end repeat
                            end if
                        end try
                    end repeat
                    repeat with fKind in {{footer primary, footer first page, footer even pages}}
                        try
                            set ftrRange to content of (get footer s index fKind)
                            set fFtr to every field of ftrRange
                            if (count of fFtr) > 0 then
                                set storiesUpdated to storiesUpdated + 1
                                repeat with f in fFtr
                                    update f
                                    set fieldsUpdated to fieldsUpdated + 1
                                end repeat
                            end if
                        end try
                    end repeat
                end repeat
            end try
            save targetDoc
            if not {was_open_flag} then
                close targetDoc saving no
            end if
            return (storiesUpdated as string) & "," & (fieldsUpdated as string)
        on error errMsg
            return "ERR:" & errMsg
        end try
    end tell
end timeout"#
        );

        let out = run_osascript(&script)?;
        if !out.status.success() {
            let stderr = std::str::from_utf8(&out.stderr)
                .unwrap_or("osascript failed")
                .trim();
            return Err(BridgeError::Automation(stderr.to_string()));
        }
        let stdout = std::str::from_utf8(&out.stdout)
            .map_err(|e| BridgeError::Automation(format!("non-UTF-8 osascript output: {e}")))?
            .trim();
        if let Some(err) = stdout.strip_prefix("ERR:") {
            return Err(BridgeError::Automation(err.to_string()));
        }
        let parts: Vec<&str> = stdout.split(',').collect();
        if parts.len() == 2
            && let (Ok(stories_updated), Ok(fields_updated)) = (
                parts[0].trim().parse::<usize>(),
                parts[1].trim().parse::<usize>(),
            )
        {
            return Ok(FieldSyncBridgeReport {
                updated_via: "macos_word_applescript".to_string(),
                stories_updated,
                fields_updated,
                zotero_running: None,
                notes: if was_already_open {
                    vec![
                        "Updated fields and saved already-open Microsoft Word document".to_string(),
                    ]
                } else {
                    vec![
                        "Opened document in Microsoft Word, updated fields, saved, and closed"
                            .to_string(),
                    ]
                },
            });
        }
        Err(BridgeError::Automation(format!(
            "unexpected osascript sync_fields output: {stdout}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_applescript_and_resolves_word_lock_file() {
        assert_eq!(escape_applescript(r#"a"b\c"#), r#"a\"b\\c"#);
        assert_eq!(
            escape_applescript("line1\r\nline2\tcol\0"),
            r"line1\r\nline2\tcol"
        );
        let lock = lock_file_path(Path::new("/tmp/manuscript.docx")).unwrap();
        assert_eq!(lock, Path::new("/tmp/~$manuscript.docx"));
    }

    #[test]
    fn applescript_doc_matcher_uses_full_name_before_basename() {
        let block = applescript_find_doc_block(
            Path::new("/tmp/dir_b/paper.docx"),
            Path::new("/tmp/dir_b/paper.docx"),
            "paper.docx",
        );
        assert!(block.contains("full name of d"));
        assert!(block.contains("POSIX path of"));
        assert!(block.contains("/tmp/dir_b/paper.docx"));
    }

    #[test]
    fn save_and_close_script_guards_save_on_saved_property() {
        let script = build_save_and_close_script(
            Path::new("/tmp/manuscript.docx"),
            Path::new("/tmp/manuscript.docx"),
            "manuscript.docx",
        );

        assert!(script.contains("saved of targetDoc"));
        assert!(script.contains("return \"CLOSED\""));
        assert!(script.contains("return \"NOT_OPEN\""));

        let dirty_idx = script
            .find("if docSaved is false then")
            .expect("missing dirty branch");
        let else_idx = script[dirty_idx..]
            .find("else")
            .map(|rel| dirty_idx + rel)
            .expect("missing unmodified else branch");
        let end_if_idx = script[else_idx..]
            .find("end if")
            .map(|rel| else_idx + rel)
            .expect("missing end if for saved branch");

        let dirty_branch = &script[dirty_idx..else_idx];
        let clean_branch = &script[else_idx..end_if_idx];

        assert!(
            dirty_branch.contains("save targetDoc"),
            "dirty branch must save targetDoc: {dirty_branch}"
        );
        assert!(
            dirty_branch.contains("close targetDoc saving yes"),
            "dirty branch must close saving yes: {dirty_branch}"
        );
        assert!(
            !dirty_branch.contains("close targetDoc saving no"),
            "dirty branch must not discard unsaved edits: {dirty_branch}"
        );

        assert!(
            !clean_branch.contains("save targetDoc"),
            "unmodified branch must not call save targetDoc: {clean_branch}"
        );
        assert!(
            clean_branch.contains("close targetDoc saving no"),
            "unmodified branch must close saving no: {clean_branch}"
        );
        assert!(
            !clean_branch.contains("saving yes"),
            "unmodified branch must not pass saving yes: {clean_branch}"
        );

        assert_eq!(script.matches("save targetDoc").count(), 1);
    }

    #[test]
    fn timeout_runner_kills_stalled_subprocess() {
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("5");
        let start = Instant::now();
        let err = run_command_with_timeout(cmd, Duration::from_millis(80)).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(err.to_string().contains("timed out"));
    }

    #[test]
    fn builds_sandbox_safe_pdf_temp_candidates() {
        let cands = build_pdf_temp_candidates(
            Path::new("/tmp/a/manuscript.docx"),
            Path::new("/tmp/b/out.pdf"),
        );
        assert!(
            cands
                .iter()
                .any(|p| p.parent() == Some(Path::new("/tmp/b")))
        );
        assert!(
            cands
                .iter()
                .any(|p| p.parent() == Some(Path::new("/tmp/a")))
        );
        assert!(cands.iter().all(|p| {
            p.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("wordx-tmp-")
        }));
    }

    #[test]
    fn strips_w_dirty_and_update_fields_without_touching_unrelated_xml() {
        let doc_xml = r#"<w:document><w:body><w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r><w:fldSimple w:instr="a > b" w:dirty="1"><w:r><w:t>w:dirty="true"</w:t></w:r></w:fldSimple></w:p></w:body></w:document>"#;
        let stripped = strip_dirty_fields_xml(doc_xml).expect("should strip w:dirty");
        assert_eq!(
            stripped,
            r#"<w:document><w:body><w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:fldSimple w:instr="a > b"><w:r><w:t>w:dirty="true"</w:t></w:r></w:fldSimple></w:p></w:body></w:document>"#
        );
        assert!(strip_dirty_fields_xml(r#"<w:document><w:body/></w:document>"#).is_none());

        let settings =
            r#"<w:settings><w:zoom w:percent="100"/><w:updateFields w:val="true"/></w:settings>"#;
        let stripped_settings =
            strip_update_fields_xml(settings).expect("should strip w:updateFields");
        assert_eq!(
            stripped_settings,
            r#"<w:settings><w:zoom w:percent="100"/></w:settings>"#
        );
        assert!(
            strip_update_fields_xml(r#"<w:settings><w:zoom w:percent="100"/></w:settings>"#)
                .is_none()
        );
    }

    #[test]
    fn stages_docx_without_mutating_source_preserves_untouched_parts_and_cleans_up() {
        let src_dir = std::env::temp_dir().join(format!(
            "wordx-macos-stage-src-{}",
            STAGED_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&src_dir).unwrap();
        let _src_guard = TempDirGuard(src_dir.clone());
        let src_docx = src_dir.join("manuscript.docx");

        let doc_xml = br#"<?xml version="1.0" encoding="UTF-8"?><w:document><w:body><w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r></w:p></w:body></w:document>"#;
        let settings_xml =
            br#"<w:settings><w:zoom w:percent="100"/><w:updateFields w:val="1"/></w:settings>"#;
        let styles_xml =
            br#"<w:styles><w:style w:type="paragraph" w:styleId="Normal"/></w:styles>"#;
        let media_bytes = b"\x89PNG\r\n\x1a\nFAKEPNGPAYLOAD";

        {
            let file = fs::File::create(&src_docx).unwrap();
            let mut writer = ZipWriter::new(file);
            let deflated =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

            writer.start_file("word/document.xml", deflated).unwrap();
            writer.write_all(doc_xml).unwrap();
            writer.start_file("word/settings.xml", deflated).unwrap();
            writer.write_all(settings_xml).unwrap();
            writer.start_file("word/styles.xml", deflated).unwrap();
            writer.write_all(styles_xml).unwrap();
            writer.start_file("word/media/image1.png", stored).unwrap();
            writer.write_all(media_bytes).unwrap();
            writer.finish().unwrap();
        }

        let orig_bytes = fs::read(&src_docx).unwrap();
        let (orig_styles_crc, orig_media_crc) = {
            let mut ar =
                ZipArchive::new(BufReader::new(fs::File::open(&src_docx).unwrap())).unwrap();
            let sc = ar.by_name("word/styles.xml").unwrap().crc32();
            let mc = ar.by_name("word/media/image1.png").unwrap().crc32();
            (sc, mc)
        };

        let (stage_guard, staged_docx) = stage_docx_without_dirty_fields(&src_docx)
            .unwrap()
            .expect("expected staged copy when dirty/updateFields present");
        let stage_dir = stage_guard.0.clone();
        assert_ne!(staged_docx, src_docx);
        assert!(staged_docx.exists());
        assert_eq!(fs::read(&src_docx).unwrap(), orig_bytes);

        {
            let mut ar =
                ZipArchive::new(BufReader::new(fs::File::open(&staged_docx).unwrap())).unwrap();
            let mut staged_doc = String::new();
            ar.by_name("word/document.xml")
                .unwrap()
                .read_to_string(&mut staged_doc)
                .unwrap();
            assert!(!staged_doc.contains("w:dirty"));
            assert!(staged_doc.contains(r#"<w:fldChar w:fldCharType="begin"/>"#));

            let mut staged_settings = String::new();
            ar.by_name("word/settings.xml")
                .unwrap()
                .read_to_string(&mut staged_settings)
                .unwrap();
            assert!(!staged_settings.contains("w:updateFields"));

            assert_eq!(
                ar.by_name("word/styles.xml").unwrap().crc32(),
                orig_styles_crc
            );
            assert_eq!(
                ar.by_name("word/media/image1.png").unwrap().crc32(),
                orig_media_crc
            );
        }

        drop(stage_guard);
        assert!(!stage_dir.exists());
        assert!(!staged_docx.exists());
    }

    #[test]
    fn skips_staging_when_no_dirty_or_update_fields_present() {
        let src_dir = std::env::temp_dir().join(format!(
            "wordx-macos-stage-clean-{}",
            STAGED_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&src_dir).unwrap();
        let _src_guard = TempDirGuard(src_dir.clone());
        let src_docx = src_dir.join("clean.docx");

        {
            let file = fs::File::create(&src_docx).unwrap();
            let mut writer = ZipWriter::new(file);
            let deflated =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            writer.start_file("word/document.xml", deflated).unwrap();
            writer
                .write_all(br#"<w:document><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>"#)
                .unwrap();
            writer.start_file("word/settings.xml", deflated).unwrap();
            writer
                .write_all(br#"<w:settings><w:zoom w:percent="100"/></w:settings>"#)
                .unwrap();
            writer.start_file("word/media/image1.png", stored).unwrap();
            writer.write_all(b"\x89PNG\r\n\x1a\nCLEAN").unwrap();
            writer.finish().unwrap();
        }

        assert!(
            stage_docx_without_dirty_fields(&src_docx)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn parses_save_and_close_output_across_success_and_error_cases() {
        assert!(parse_save_and_close_output(true, "CLOSED\n", "").unwrap());
        assert!(!parse_save_and_close_output(true, "  NOT_OPEN\r\n", "").unwrap());

        let tcc_err = parse_save_and_close_output(
            false,
            "",
            "execution error: Not authorized to send Apple events to Microsoft Word. (-1743)",
        )
        .unwrap_err();
        assert!(
            matches!(tcc_err, BridgeError::Automation(ref m) if m.contains("-1743") && m.contains("Not authorized")),
            "unexpected TCC error: {tcc_err:?}"
        );

        let nonzero_with_closed =
            parse_save_and_close_output(false, "CLOSED", "osascript aborted").unwrap_err();
        assert!(
            matches!(nonzero_with_closed, BridgeError::Automation(ref m) if m.contains("osascript aborted")),
            "unexpected non-zero error: {nonzero_with_closed:?}"
        );

        let nonzero_empty = parse_save_and_close_output(false, "", "").unwrap_err();
        assert!(matches!(nonzero_empty, BridgeError::Automation(_)));

        let nonzero_stdout_err =
            parse_save_and_close_output(false, "ERR: failed in script", "").unwrap_err();
        assert!(
            matches!(nonzero_stdout_err, BridgeError::Automation(ref m) if m.contains("failed in script"))
        );

        let app_err =
            parse_save_and_close_output(true, "ERR: document is read-only", "").unwrap_err();
        assert!(
            matches!(app_err, BridgeError::Automation(ref m) if m.contains("document is read-only"))
        );

        let empty_ok = parse_save_and_close_output(true, "   ", "").unwrap_err();
        assert!(
            matches!(empty_ok, BridgeError::Automation(ref m) if m.contains("unexpected osascript save_and_close output"))
        );

        let unexpected_ok = parse_save_and_close_output(true, "MAYBE", "").unwrap_err();
        assert!(matches!(unexpected_ok, BridgeError::Automation(ref m) if m.contains("MAYBE")));
    }

    #[test]
    fn locate_phrase_script_uses_range_find_resets_state_and_caps_255_chars() {
        let p = Path::new("/tmp/manuscript.docx");
        let script =
            build_locate_phrase_script(p, p, "manuscript.docx", "alpha\r\nbeta\tgamma", true);

        assert!(script.contains("create range start 0 end 0"));
        assert!(script.contains("find object of myRange"));
        assert!(!script.contains("find object of sel"));
        assert!(!script.contains("find object of selection"));
        assert!(script.contains("clear formatting myFind"));
        assert!(script.contains("set match wildcards of myFind to false"));
        assert!(script.contains("set forward of myFind to true"));
        assert!(script.contains("set wrap of myFind to find stop"));
        assert!(script.contains("(found of myFind) is false"));
        assert!(!script.contains("set found to execute find"));
        assert!(script.contains("active end adjusted page number"));
        assert!(script.contains("first character line number"));
        assert!(script.contains(r#"set content of myFind to "alpha beta gamma""#));

        // Ensure `select myRange` is never executed before `execute find myFind` (prevents miss pollution).
        let exec_idx = script.find("execute find myFind").unwrap();
        let sel_idx = script.find("select myRange").unwrap();
        assert!(sel_idx > exec_idx);

        // Verify >255-char CJK and ASCII truncation in generated script.
        let cjk_long = "全球变暖导致环流减弱".repeat(30); // 300 CJK chars
        let cjk_script = build_locate_phrase_script(p, p, "manuscript.docx", &cjk_long, false);
        let cjk_marker = "set content of myFind to \"";
        let cjk_start = cjk_script.find(cjk_marker).unwrap() + cjk_marker.len();
        let cjk_end = cjk_start + cjk_script[cjk_start..].find('"').unwrap();
        let cjk_needle = &cjk_script[cjk_start..cjk_end];
        assert_eq!(cjk_needle.chars().count(), 200);

        let ascii_long = "circulation ".repeat(30); // 360 chars
        let ascii_script = build_locate_phrase_script(p, p, "manuscript.docx", &ascii_long, false);
        let ascii_start = ascii_script.find(cjk_marker).unwrap() + cjk_marker.len();
        let ascii_end = ascii_start + ascii_script[ascii_start..].find('"').unwrap();
        let ascii_needle = &ascii_script[ascii_start..ascii_end];
        assert!(ascii_needle.chars().count() <= 200);
        assert!(ascii_needle.ends_with("circulation"));
    }

    #[test]
    fn locate_phrase_1708_helpers_and_output_parser_handle_misses_and_errors() {
        assert_eq!(
            parse_locate_phrase_output(true, "NOT_FOUND\n", "").unwrap(),
            None
        );
        assert_eq!(
            parse_locate_phrase_output(true, " 7 , 18 \n", "").unwrap(),
            Some(PageLine { page: 7, line: 18 })
        );
        // Empty stdout on exit 0 must never silently resolve to Page 1, Line 1.
        assert!(matches!(
            parse_locate_phrase_output(true, "", ""),
            Err(BridgeError::Automation(_))
        ));
        assert!(matches!(
            parse_locate_phrase_output(true, "ERR:-1708:not understood", ""),
            Err(BridgeError::Automation(ref m)) if is_apple_event_1708_error(m)
        ));

        assert!(is_apple_event_1708_error(
            "“Microsoft Word”遇到一个错误：“find”不理解“execute find”信息。"
        ));
        assert!(is_apple_event_1708_error(
            "Microsoft Word got an error: find doesn’t understand the execute find message."
        ));

        let shortened = shorten_for_1708_retry("Hadley cell widening under greenhouse forcing");
        assert!(shortened.chars().count() <= 32);
        assert_eq!(shortened, "Hadley cell widening under");

        let cjk_shortened = shorten_for_1708_retry(&"气候变化".repeat(15));
        assert_eq!(cjk_shortened.chars().count(), 32);

        let diag = format_apple_event_1708_error("-1708:not understood", "Hadley cell widening");
        assert!(diag.contains("-1708"));
        assert!(diag.contains("execute find"));
        assert!(diag.contains("Hadley cell widening"));
    }

    #[test]
    fn locate_phrases_batch_script_and_parser_handle_multi_queries() {
        let p = Path::new("/tmp/manuscript.docx");
        let script = build_locate_phrases_script(
            p,
            p,
            "manuscript.docx",
            &["first\nclause", "second\tclause", "missing"],
            true,
        );
        assert!(
            script.contains("set queryList to {\"first clause\", \"second clause\", \"missing\"}")
        );
        assert!(script.contains("create range start 0 end 0"));
        assert!(script.contains("clear formatting myFind"));
        assert!(script.contains("set match wildcards of myFind to false"));
        assert!(script.contains("(found of myFind) is false"));
        assert!(script.contains("repeat with qIdx from 1 to (count of queryList)"));

        let parsed = parse_locate_phrases_output(
            true,
            "1:FOUND:2,14\n2:NOT_FOUND\n3:FOUND:9,4\n",
            "",
            &["first clause", "second clause", "missing"],
        )
        .unwrap();
        assert_eq!(
            parsed,
            vec![
                Some(PageLine { page: 2, line: 14 }),
                None,
                Some(PageLine { page: 9, line: 4 }),
            ]
        );

        let err_1708 = parse_locate_phrases_output(
            true,
            "1:FOUND:2,14\n2:ERR:-1708:不理解\n",
            "",
            &["first", "second"],
        )
        .unwrap_err();
        assert!(
            matches!(err_1708, BridgeError::Automation(ref m) if m.contains("-1708") && m.contains("second"))
        );
    }
}
