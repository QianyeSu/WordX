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
    export_pdf_libreoffice, move_file_cross_fs, run_command_with_timeout,
};

pub struct MacOsWordBridge;

const OSASCRIPT_TIMEOUT_SECS: u64 = 15;

fn escape_applescript(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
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
    } else if let Some(prefix) = tag.strip_suffix('>') {
        (&prefix[prefix_len..], ">")
    } else {
        return None;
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
    let mut cmd = Command::new("osascript");
    cmd.args(["-e", script]);
    run_command_with_timeout(cmd, Duration::from_secs(OSASCRIPT_TIMEOUT_SECS + 2))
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
    if let Some(container_tmp) = word_container_tmp_dir() {
        if !dirs.contains(&container_tmp) {
            dirs.push(container_tmp);
        }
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
        if let Ok(out) = run_osascript(&probe) {
            if String::from_utf8_lossy(&out.stdout).trim() == "YES" {
                return true;
            }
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
        let raw_abs = absolutize_path(doc_path);
        let abs = fs::canonicalize(&raw_abs).unwrap_or_else(|_| raw_abs.clone());
        let doc_name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?;
        let escaped_phrase = escape_applescript(phrase);

        // Open a staged field-safe copy via LaunchServices if Word isn't running or doesn't have it open.
        let was_already_open = self.is_live()
            && wait_until_doc_open(&abs, &raw_abs, doc_name, Duration::from_millis(400));
        let mut _staged_guard: Option<TempDirGuard> = None;
        let (target_abs, target_raw, target_name) = if was_already_open {
            (abs.clone(), raw_abs.clone(), doc_name.to_string())
        } else {
            if !abs.exists() {
                return Err(BridgeError::InvalidPath(doc_path.display().to_string()));
            }
            match stage_docx_without_dirty_fields(&abs)? {
                Some((guard, staged_path)) => {
                    _staged_guard = Some(guard);
                    let staged_abs =
                        fs::canonicalize(&staged_path).unwrap_or_else(|_| staged_path.clone());
                    let staged_name = staged_abs
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(doc_name)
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
                    let _ = wait_until_doc_open(&abs, &raw_abs, doc_name, Duration::from_secs(4));
                    (abs.clone(), raw_abs.clone(), doc_name.to_string())
                }
            }
        };

        let find_block = applescript_find_doc_block(&target_abs, &target_raw, &target_name);
        let was_open_flag = if was_already_open { "true" } else { "false" };
        let script = format!(
            r#"with timeout of {OSASCRIPT_TIMEOUT_SECS} seconds
    tell application "Microsoft Word"
        try
{find_block}
            if targetDoc is missing value then
                return "ERR:document not open in Microsoft Word"
            end if
            tell targetDoc
                set myRange to create range start 0 end 0
                select myRange
            end tell
            set sel to selection
            set myFind to find object of sel
            set content of myFind to "{escaped_phrase}"
            set found to execute find myFind
            if found is false then
                set outVal to "NOT_FOUND"
            else
                set pageNum to (get selection information sel information type active end page number)
                set lineNum to (get selection information sel information type first character line number)
                set outVal to (pageNum as string) & "," & (lineNum as string)
            end if
            if not {was_open_flag} then
                close targetDoc saving no
            end if
            return outVal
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

        let out = run_osascript(&script)?;
        if !out.status.success() {
            return Err(BridgeError::Automation(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if let Some(err) = stdout.strip_prefix("ERR:") {
            return Err(BridgeError::Automation(err.to_string()));
        }
        if stdout == "NOT_FOUND" || stdout.is_empty() {
            return Ok(None);
        }
        let parts: Vec<&str> = stdout.split(',').collect();
        if parts.len() == 2 {
            if let (Ok(page), Ok(line)) = (parts[0].trim().parse(), parts[1].trim().parse()) {
                return Ok(Some(PageLine { page, line }));
            }
        }
        Err(BridgeError::Automation(format!(
            "unexpected osascript locate output: {stdout}"
        )))
    }

    fn export_pdf(&self, doc_path: &Path, out_pdf: &Path) -> Result<(), BridgeError> {
        if !doc_path.exists() {
            return Err(BridgeError::InvalidPath(doc_path.display().to_string()));
        }
        if let Some(parent) = out_pdf.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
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
        if parts.len() == 2 {
            if let (Ok(stories_updated), Ok(fields_updated)) = (
                parts[0].trim().parse::<usize>(),
                parts[1].trim().parse::<usize>(),
            ) {
                return Ok(FieldSyncBridgeReport {
                    updated_via: "macos_word_applescript".to_string(),
                    stories_updated,
                    fields_updated,
                    zotero_running: None,
                    notes: if was_already_open {
                        vec![
                            "Updated fields and saved already-open Microsoft Word document"
                                .to_string(),
                        ]
                    } else {
                        vec![
                            "Opened document in Microsoft Word, updated fields, saved, and closed"
                                .to_string(),
                        ]
                    },
                });
            }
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
}
