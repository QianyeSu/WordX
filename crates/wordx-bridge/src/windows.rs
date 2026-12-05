use std::collections::HashMap;
use std::fs;
use std::io::{BufReader, BufWriter, Read, Write};
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "windows")]
use std::thread;
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};
use std::time::{SystemTime, UNIX_EPOCH};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::{BridgeError, PageLine, escape_ps_single, sanitize_locate_query};
#[cfg(target_os = "windows")]
use crate::{
    FieldSyncBridgeReport, WordBridge, absolutize_path, export_pdf_libreoffice,
    run_command_with_timeout,
};

#[cfg(target_os = "windows")]
pub struct WindowsWordBridge;

pub(crate) const PS_UTF8_PRELUDE: &str = "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8;";

#[cfg(target_os = "windows")]
const PS_LIVE_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(target_os = "windows")]
const PS_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(target_os = "windows")]
const PS_SYNC_TIMEOUT: Duration = Duration::from_secs(45);
#[cfg(target_os = "windows")]
const PS_EXPORT_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(target_os = "windows")]
const LOCK_RELEASE_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static STAGED_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TempDirGuard(PathBuf);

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

pub(crate) fn clean_windows_path(path: &Path) -> String {
    let raw = path.display().to_string();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        raw
    }
}

/// Decodes PowerShell stdout/stderr bytes cleanly without panicking on legacy CP936/GBK bytes.
pub(crate) fn decode_ps_bytes(bytes: &[u8]) -> String {
    let mut slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(s) = std::str::from_utf8(slice) {
        return s.trim().to_string();
    }
    let mut out = String::with_capacity(slice.len());
    while !slice.is_empty() {
        match std::str::from_utf8(slice) {
            Ok(valid) => {
                out.push_str(valid);
                break;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if valid_len > 0
                    && let Ok(v) = std::str::from_utf8(&slice[..valid_len])
                {
                    out.push_str(v);
                }
                out.push('\u{FFFD}');
                let skip = err.error_len().unwrap_or(1);
                slice = &slice[valid_len + skip..];
            }
        }
    }
    out.trim().to_string()
}

pub(crate) fn windows_lock_file_paths(doc_path: &Path) -> Vec<PathBuf> {
    let raw = doc_path.to_string_lossy();
    let Some(sep_idx) = raw.rfind(['/', '\\']) else {
        let Some(name) = doc_path.file_name().and_then(|n| n.to_str()) else {
            return Vec::new();
        };
        return vec![
            PathBuf::from(format!("~${name}")),
            PathBuf::from(format!(".~{name}")),
        ];
    };
    let sep = &raw[sep_idx..=sep_idx];
    let dir = &raw[..sep_idx];
    let name = &raw[sep_idx + 1..];
    if name.is_empty() {
        return Vec::new();
    }
    vec![
        PathBuf::from(format!("{dir}{sep}~${name}")),
        PathBuf::from(format!("{dir}{sep}.~{name}")),
    ]
}

pub(crate) fn looks_like_onedrive_path(doc_path: &Path) -> bool {
    let lower = doc_path.to_string_lossy().to_ascii_lowercase();
    lower.contains("onedrive") || lower.contains("sharepoint") || lower.contains("d.docs.live.net")
}

#[cfg(test)]
pub(crate) fn is_timeout_error(err: &BridgeError) -> bool {
    matches!(err, BridgeError::Automation(msg) if msg.contains("timed out"))
}

pub(crate) fn classify_windows_error(raw: &str, doc_path: &Path, wps_running: bool) -> BridgeError {
    let trimmed = raw.trim();
    if let Some(msg) = trimmed.strip_prefix("WORDX_READONLY:") {
        return BridgeError::Automation(msg.trim().to_string());
    }
    if let Some(msg) = trimmed.strip_prefix("WORDX_ONEDRIVE_LOCK:") {
        return BridgeError::Automation(msg.trim().to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("timed out") {
        return BridgeError::Automation(trimmed.to_string());
    }
    if wps_running
        || lower.contains("wps")
        || lower.contains("kingsoft")
        || lower.contains("et.exe")
    {
        return BridgeError::Automation(format!(
            "file '{}' appears to be locked by WPS Office (wps.exe): close it in WPS Office and retry ({trimmed})",
            doc_path.display()
        ));
    }
    if looks_like_onedrive_path(doc_path)
        && (lower.contains("0x800a")
            || lower.contains("save")
            || lower.contains("permission")
            || lower.contains("locked")
            || lower.contains("in use")
            || lower.contains("sharepoint")
            || lower.contains("onedrive")
            || lower.contains("autosave"))
    {
        return BridgeError::Automation(format!(
            "OneDrive AutoSave or cloud sync lock prevented Word automation on '{}': pause OneDrive AutoSave/sync or close the document in Word and retry ({trimmed})",
            doc_path.display()
        ));
    }
    BridgeError::Automation(trimmed.to_string())
}

fn ps_find_doc_block(track_was_open: bool) -> &'static str {
    if track_was_open {
        r#"foreach ($d in @($word.Documents)) {
    if ($d.FullName -ieq $targetFull) { $doc = $d; $wasOpen = $true; break }
}
if ($null -eq $doc) {
    foreach ($d in @($word.Documents)) {
        if ([string]::IsNullOrEmpty($d.Path) -and $d.Name -ieq $targetName) { $doc = $d; $wasOpen = $true; break }
    }
}
if ($null -eq $doc) {
    foreach ($d in @($word.Documents)) {
        if (($d.FullName -match '^https?://' -or $d.Path -match '^https?://') -and $d.Name -ieq $targetName) { $doc = $d; $wasOpen = $true; break }
    }
}"#
    } else {
        r#"foreach ($d in @($word.Documents)) {
    if ($d.FullName -ieq $targetFull) { $doc = $d; break }
}
if ($null -eq $doc) {
    foreach ($d in @($word.Documents)) {
        if ([string]::IsNullOrEmpty($d.Path) -and $d.Name -ieq $targetName) { $doc = $d; break }
    }
}
if ($null -eq $doc) {
    foreach ($d in @($word.Documents)) {
        if (($d.FullName -match '^https?://' -or $d.Path -match '^https?://') -and $d.Name -ieq $targetName) { $doc = $d; break }
    }
}"#
    }
}

pub(crate) fn build_is_live_script() -> String {
    format!(
        "{PS_UTF8_PRELUDE}\ntry {{ [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application') | Out-Null; Write-Output 'LIVE' }} catch {{ Write-Output 'NONE' }}\nexit 0"
    )
}

fn ps_acquire_word_block(create_if_missing: bool) -> String {
    let acquire_live = r#"$candidate = $null
    try {
        $candidate = [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application')
        if ($null -ne $candidate) {
            try {
                $docs = $candidate.Documents
                if ($null -ne $docs) {
                    $null = $docs.Count
                    $word = $candidate
                }
                $docs = $null
            } catch {}
            if ($null -eq $word) {
                try { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($candidate) } catch {}
            }
            $candidate = $null
        }
    } catch {}"#;

    if create_if_missing {
        format!(
            r#"$preWordPids = @(Get-Process -Name 'WINWORD' -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Id)
    {acquire_live}
    if ($null -eq $word) {{
        if ($preWordPids.Count -gt 0) {{ Start-Sleep -Milliseconds 200 }}
        $word = New-Object -ComObject Word.Application
        $created = $true
        $postWordPids = @(Get-Process -Name 'WINWORD' -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Id)
        $createdWordPids = @($postWordPids | Where-Object {{ $preWordPids -notcontains $_ }})
    }}"#
        )
    } else {
        acquire_live.to_string()
    }
}

pub(crate) fn build_is_doc_open_script(abs_str: &str, name: &str) -> String {
    format!(
        r#"{PS_UTF8_PRELUDE}
$ErrorActionPreference = 'Stop'
try {{ $word = [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application') }} catch {{ Write-Output 'NOT_OPEN'; exit 0 }}
$targetFull = '{full_path}'
$targetName = '{name}'
$doc = $null
{find_block}
if ($null -eq $doc) {{ Write-Output 'NOT_OPEN' }} else {{ Write-Output 'OPEN' }}
exit 0
"#,
        full_path = escape_ps_single(abs_str),
        name = escape_ps_single(name),
        find_block = ps_find_doc_block(false),
    )
}

pub(crate) fn build_save_and_close_script(abs_str: &str, name: &str) -> String {
    let acquire_block = ps_acquire_word_block(false);
    format!(
        r#"{PS_UTF8_PRELUDE}
$ErrorActionPreference = 'Stop'
$word = $null
$doc = $null
$d = $null
$result = 'NOT_OPEN'
try {{
    {acquire_block}
    if ($null -ne $word) {{
        $targetFull = '{full_path}'
        $targetName = '{name}'
        {find_block}
        if ($null -ne $doc) {{
            if ($doc.ReadOnly) {{
                throw "WORDX_READONLY: Document '$($doc.Name)' is open Read-Only in Word (dismiss Protected View or unlock the file before saving)."
            }}
            if (-not $doc.Saved) {{
                if (-not [string]::IsNullOrEmpty($doc.Path)) {{
                    try {{
                        $doc.Save()
                    }} catch {{
                        if ($doc.FullName -match '^https?://' -or $doc.Path -match '^https?://') {{
                            throw "WORDX_ONEDRIVE_LOCK: Failed to save OneDrive/SharePoint document '$($doc.FullName)' (pause OneDrive AutoSave or close the file in Word): $($_.Exception.Message)"
                        }}
                        throw
                    }}
                }}
                $closeOpt = -1
                try {{ $doc.Close([ref]$closeOpt) }} catch {{ try {{ $doc.Close(-1) }} catch {{ $doc.Close() }} }}
            }} else {{
                $closeOpt = 0
                try {{ $doc.Close([ref]$closeOpt) }} catch {{ try {{ $doc.Close(0) }} catch {{ $doc.Close() }} }}
            }}
            $result = 'CLOSED'
        }}
    }}
}} catch {{
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}} finally {{
    $d = $null
    if ($null -ne $doc) {{ try {{ [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($doc) }} catch {{}}; $doc = $null }}
    if ($null -ne $word) {{ try {{ [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($word) }} catch {{}}; $word = $null }}
    [GC]::Collect()
    [GC]::WaitForPendingFinalizers()
    [GC]::Collect()
}}
Write-Output $result
exit 0
"#,
        full_path = escape_ps_single(abs_str),
        name = escape_ps_single(name),
        find_block = ps_find_doc_block(false),
    )
}

pub(crate) fn build_reopen_script(abs_str: &str) -> String {
    let acquire_block = ps_acquire_word_block(true);
    format!(
        r#"{PS_UTF8_PRELUDE}
$ErrorActionPreference = 'Stop'
$created = $false
$word = $null
$createdWordPids = @()
try {{
    {acquire_block}
    $word.Visible = $true
    $word.Documents.Open('{path}') | Out-Null
    try {{ $word.Activate() }} catch {{}}
    Write-Output 'REOPENED'
    exit 0
}} catch {{
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}} finally {{
    if ($null -ne $word) {{ try {{ [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($word) }} catch {{}}; $word = $null }}
}}
"#,
        path = escape_ps_single(abs_str)
    )
}

fn ps_com_finally_block(extra_vars_to_null: &str) -> String {
    format!(
        r#"catch {{
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}} finally {{
    {extra_vars_to_null}if (-not $wasOpen -and $null -ne $doc) {{ $closeOpt = 0; try {{ $doc.Close([ref]$closeOpt) }} catch {{ try {{ $doc.Close(0) }} catch {{}} }} }}
    if ($null -ne $doc) {{ try {{ [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($doc) }} catch {{}}; $doc = $null }}
    if ($created -and $null -ne $word) {{ $quitOpt = 0; try {{ $word.Quit([ref]$quitOpt) }} catch {{ try {{ $word.Quit() }} catch {{}} }} }}
    if ($null -ne $word) {{ try {{ [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($word) }} catch {{}}; $word = $null }}
    [GC]::Collect()
    [GC]::WaitForPendingFinalizers()
    [GC]::Collect()
    if ($created -and $createdWordPids.Count -gt 0) {{
        for ($i = 0; $i -lt 50; $i++) {{
            $alive = @(Get-Process -Id $createdWordPids -ErrorAction SilentlyContinue)
            if ($alive.Count -eq 0) {{ break }}
            Start-Sleep -Milliseconds 100
        }}
    }}
}}"#
    )
}

pub(crate) fn build_locate_phrase_script(abs_str: &str, name: &str, phrase: &str) -> String {
    let acquire_block = ps_acquire_word_block(true);
    let finally_block = ps_com_finally_block("$find = $null; $rng = $null\n    ");
    let sanitized = sanitize_locate_query(phrase);
    format!(
        r#"{PS_UTF8_PRELUDE}
$ErrorActionPreference = 'Stop'
$created = $false
$word = $null
$doc = $null
$rng = $null
$find = $null
$createdWordPids = @()
$wasOpen = $false
$result = 'NOT_FOUND'
$needle = '{phrase}'
try {{
    {acquire_block}
    $targetFull = '{path}'
    $targetName = '{name}'
    {find_block}
    if ($null -eq $doc) {{ $doc = $word.Documents.Open('{path}', $false, $true) }}
    if (-not [string]::IsNullOrEmpty($needle)) {{
        $rng = $doc.Range(0, 0)
        $find = $rng.Find
        $find.ClearFormatting()
        $find.Text = $needle
        $find.Forward = $true
        $find.Wrap = 0
        $find.MatchWildcards = $false
        $find.MatchCase = $false
        $find.MatchWholeWord = $false
        $find.MatchSoundsLike = $false
        $find.MatchAllWordForms = $false
        $find.Format = $false
        if ($find.Execute()) {{
            $page = $rng.Information(3)
            $line = $rng.Information(10)
            $result = "$page,$line"
        }}
    }}
}} {finally_block}
Write-Output $result
exit 0
"#,
        name = escape_ps_single(name),
        path = escape_ps_single(abs_str),
        phrase = escape_ps_single(&sanitized),
        find_block = ps_find_doc_block(true),
    )
}

pub(crate) fn build_locate_phrases_script(abs_str: &str, name: &str, phrases: &[&str]) -> String {
    let acquire_block = ps_acquire_word_block(true);
    let finally_block = ps_com_finally_block("$find = $null; $rng = $null\n    ");
    let query_literals: Vec<String> = phrases
        .iter()
        .map(|p| {
            let sanitized = sanitize_locate_query(p);
            format!("'{}'", escape_ps_single(&sanitized))
        })
        .collect();
    let queries_joined = query_literals.join(", ");
    format!(
        r#"{PS_UTF8_PRELUDE}
$ErrorActionPreference = 'Stop'
$created = $false
$word = $null
$doc = $null
$rng = $null
$find = $null
$createdWordPids = @()
$wasOpen = $false
$queries = @({queries_joined})
$results = @()
try {{
    {acquire_block}
    $targetFull = '{path}'
    $targetName = '{name}'
    {find_block}
    if ($null -eq $doc) {{ $doc = $word.Documents.Open('{path}', $false, $true) }}
    for ($qi = 0; $qi -lt $queries.Count; $qi++) {{
        $q = $queries[$qi]
        if ([string]::IsNullOrEmpty($q)) {{
            $results += "${{qi}}:NOT_FOUND"
            continue
        }}
        $rng = $doc.Range(0, 0)
        $find = $rng.Find
        $find.ClearFormatting()
        $find.Text = $q
        $find.Forward = $true
        $find.Wrap = 0
        $find.MatchWildcards = $false
        $find.MatchCase = $false
        $find.MatchWholeWord = $false
        $find.MatchSoundsLike = $false
        $find.MatchAllWordForms = $false
        $find.Format = $false
        if ($find.Execute()) {{
            $page = $rng.Information(3)
            $line = $rng.Information(10)
            $results += "${{qi}}:FOUND:$page,$line"
        }} else {{
            $results += "${{qi}}:NOT_FOUND"
        }}
    }}
}} {finally_block}
foreach ($r in $results) {{ Write-Output $r }}
exit 0
"#,
        name = escape_ps_single(name),
        path = escape_ps_single(abs_str),
        queries_joined = queries_joined,
        find_block = ps_find_doc_block(true),
    )
}

pub(crate) fn parse_locate_phrase_output(stdout: &str) -> Result<Option<PageLine>, BridgeError> {
    let trimmed = stdout.trim();
    if trimmed == "NOT_FOUND" {
        return Ok(None);
    }
    let parts: Vec<&str> = trimmed.split(',').collect();
    if parts.len() == 2
        && let (Ok(page), Ok(line)) = (parts[0].trim().parse(), parts[1].trim().parse())
    {
        return Ok(Some(PageLine { page, line }));
    }
    Err(BridgeError::Automation(format!(
        "unexpected COM locate output: {trimmed}"
    )))
}

pub(crate) fn parse_locate_phrases_output(
    stdout: &str,
    count: usize,
) -> Result<Vec<Option<PageLine>>, BridgeError> {
    let mut out = vec![None; count];
    let mut seen = vec![false; count];
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((idx_raw, rest)) = line.split_once(':') else {
            return Err(BridgeError::Automation(format!(
                "unexpected COM locate_phrases line: {line}"
            )));
        };
        let idx: usize = idx_raw.trim().parse().map_err(|_| {
            BridgeError::Automation(format!("invalid COM locate_phrases index: {line}"))
        })?;
        if idx >= count {
            return Err(BridgeError::Automation(format!(
                "out-of-range COM locate_phrases index {idx} (expected 0..{count})"
            )));
        }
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
                    "unexpected COM locate_phrases coordinates: {line}"
                )));
            }
        } else {
            return Err(BridgeError::Automation(format!(
                "unexpected COM locate_phrases output: {line}"
            )));
        }
    }
    if seen.iter().any(|&s| !s) {
        return Err(BridgeError::Automation(format!(
            "incomplete COM locate_phrases output (got {} of {count} results): {}",
            seen.iter().filter(|&&s| s).count(),
            stdout.trim()
        )));
    }
    Ok(out)
}

pub(crate) fn build_export_pdf_script(
    abs_doc_str: &str,
    doc_name: &str,
    abs_out_str: &str,
) -> String {
    let acquire_block = ps_acquire_word_block(true);
    let finally_block = ps_com_finally_block("");
    format!(
        r#"{PS_UTF8_PRELUDE}
$ErrorActionPreference = 'Stop'
$created = $false
$word = $null
$doc = $null
$createdWordPids = @()
$wasOpen = $false
try {{
    {acquire_block}
    $targetFull = '{doc_path}'
    $targetName = '{name}'
    {find_block}
    if ($null -eq $doc) {{ $doc = $word.Documents.Open('{doc_path}', $false, $true) }}
    $doc.SaveAs2('{out_pdf}', 17)
}} {finally_block}
Write-Output 'OK'
exit 0
"#,
        name = escape_ps_single(doc_name),
        doc_path = escape_ps_single(abs_doc_str),
        out_pdf = escape_ps_single(abs_out_str),
        find_block = ps_find_doc_block(true),
    )
}

pub(crate) fn build_sync_fields_script(abs_str: &str, doc_name: &str) -> String {
    let acquire_block = ps_acquire_word_block(true);
    let finally_block = ps_com_finally_block("$cur = $null; $sr = $null\n    ");
    format!(
        r#"{PS_UTF8_PRELUDE}
$ErrorActionPreference = 'Stop'
$created = $false
$word = $null
$doc = $null
$sr = $null
$cur = $null
$createdWordPids = @()
$wasOpen = $false
$stories = 0
$fields = 0
try {{
    {acquire_block}
    $targetFull = '{doc_path}'
    $targetName = '{name}'
    {find_block}
    if ($null -eq $doc) {{ $doc = $word.Documents.Open('{doc_path}') }}
    if ($doc.ReadOnly) {{
        throw "WORDX_READONLY: Document '$($doc.Name)' is open Read-Only in Word (cannot save synced fields)."
    }}
    foreach ($sr in $doc.StoryRanges) {{
        $cur = $sr
        while ($null -ne $cur) {{
            $stories++
            $fields += $cur.Fields.Count
            $cur.Fields.Update() | Out-Null
            $cur = $cur.NextStoryRange
        }}
    }}
    if (-not [string]::IsNullOrEmpty($doc.Path) -and -not $doc.Saved) {{
        $doc.Save()
    }}
}} {finally_block}
Write-Output "$stories,$fields"
exit 0
"#,
        doc_path = escape_ps_single(abs_str),
        name = escape_ps_single(doc_name),
        find_block = ps_find_doc_block(true),
    )
}

#[cfg(target_os = "windows")]
fn ps_failure_message(out: &Output) -> String {
    let err_msg = decode_ps_bytes(&out.stderr);
    if !err_msg.is_empty() {
        return err_msg;
    }
    let out_msg = decode_ps_bytes(&out.stdout);
    if !out_msg.is_empty() {
        return out_msg;
    }
    match out.status.code() {
        Some(code) => format!("PowerShell exited with status {code} and no error output"),
        None => "PowerShell terminated unexpectedly without error output".to_string(),
    }
}

#[cfg(target_os = "windows")]
fn run_powershell(script: &str, timeout: Duration) -> Result<Output, BridgeError> {
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    cmd.creation_flags(CREATE_NO_WINDOW);
    run_command_with_timeout(cmd, timeout).map_err(|e| match e {
        BridgeError::Io(io_err) if io_err.kind() == std::io::ErrorKind::NotFound => {
            BridgeError::NotAvailable("PowerShell Word COM bridge unavailable".to_string())
        }
        other => other,
    })
}

#[cfg(target_os = "windows")]
fn is_doc_open_in_word(abs_str: &str, name: &str) -> bool {
    let ps = build_is_doc_open_script(abs_str, name);
    match run_powershell(&ps, PS_LIVE_TIMEOUT) {
        Ok(out) if out.status.success() => decode_ps_bytes(&out.stdout) == "OPEN",
        _ => false,
    }
}

#[cfg(target_os = "windows")]
fn is_wps_running() -> bool {
    let ps = format!(
        "{PS_UTF8_PRELUDE}\nif (Get-Process -Name 'wps','et' -ErrorAction SilentlyContinue) {{ Write-Output 'WPS' }} else {{ Write-Output 'NONE' }}"
    );
    match run_powershell(&ps, Duration::from_secs(3)) {
        Ok(out) if out.status.success() => decode_ps_bytes(&out.stdout) == "WPS",
        _ => false,
    }
}

#[cfg(target_os = "windows")]
fn prepare_windows_locate_target(
    doc_path: &Path,
) -> Result<(Option<TempDirGuard>, PathBuf, String, String), BridgeError> {
    let abs = fs::canonicalize(doc_path).unwrap_or_else(|_| absolutize_path(doc_path));
    let abs_str = clean_windows_path(&abs);
    let name = abs
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?
        .to_string();

    let mut staged_guard: Option<TempDirGuard> = None;
    let (target_str, target_name) = if is_doc_open_in_word(&abs_str, &name) {
        (abs_str, name)
    } else {
        if !abs.exists() {
            return Err(BridgeError::InvalidPath(doc_path.display().to_string()));
        }
        match stage_docx_without_dirty_fields(&abs)? {
            Some((guard, staged_path)) => {
                staged_guard = Some(guard);
                let staged_abs = fs::canonicalize(&staged_path)
                    .unwrap_or_else(|_| absolutize_path(&staged_path));
                let staged_str = clean_windows_path(&staged_abs);
                let staged_name = staged_abs
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&name)
                    .to_string();
                (staged_str, staged_name)
            }
            None => (abs_str, name),
        }
    };
    Ok((staged_guard, abs, target_str, target_name))
}

#[cfg(target_os = "windows")]
impl WordBridge for WindowsWordBridge {
    fn is_live(&self) -> bool {
        let ps = build_is_live_script();
        match run_powershell(&ps, PS_LIVE_TIMEOUT) {
            Ok(out) if out.status.success() => decode_ps_bytes(&out.stdout) == "LIVE",
            _ => false,
        }
    }

    fn save_and_close(&self, doc_path: &Path) -> Result<bool, BridgeError> {
        let abs = fs::canonicalize(doc_path).unwrap_or_else(|_| absolutize_path(doc_path));
        let abs_str = clean_windows_path(&abs);
        let name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?;
        let ps = build_save_and_close_script(&abs_str, name);
        let out = run_powershell(&ps, PS_TIMEOUT)?;
        if !out.status.success() {
            let err_msg = ps_failure_message(&out);
            return Err(classify_windows_error(&err_msg, &abs, is_wps_running()));
        }
        let was_open = decode_ps_bytes(&out.stdout) == "CLOSED";
        let lock_paths = windows_lock_file_paths(&abs);
        if was_open {
            let deadline = Instant::now() + LOCK_RELEASE_TIMEOUT;
            while lock_paths.iter().any(|p| p.exists()) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(100));
            }
            if lock_paths.iter().any(|p| p.exists()) {
                return Err(classify_windows_error(
                    "lock file (~$) did not clear within 3s after closing in Word",
                    &abs,
                    is_wps_running(),
                ));
            }
            thread::sleep(Duration::from_millis(250));
        } else if lock_paths.iter().any(|p| p.exists()) && is_wps_running() {
            return Err(classify_windows_error(
                "active WPS Office lock file present",
                &abs,
                true,
            ));
        }
        Ok(was_open)
    }

    fn reopen(&self, doc_path: &Path) -> Result<(), BridgeError> {
        let abs = fs::canonicalize(doc_path).unwrap_or_else(|_| absolutize_path(doc_path));
        let abs_str = clean_windows_path(&abs);
        let ps = build_reopen_script(&abs_str);
        let out = run_powershell(&ps, PS_TIMEOUT)?;
        if !out.status.success() {
            let err_msg = ps_failure_message(&out);
            return Err(classify_windows_error(&err_msg, &abs, is_wps_running()));
        }
        Ok(())
    }

    fn locate_phrase(
        &self,
        doc_path: &Path,
        phrase: &str,
    ) -> Result<Option<PageLine>, BridgeError> {
        let (_staged_guard, abs, target_str, target_name) =
            prepare_windows_locate_target(doc_path)?;
        let sanitized = sanitize_locate_query(phrase);
        if sanitized.is_empty() {
            return Ok(None);
        }

        let ps = build_locate_phrase_script(&target_str, &target_name, &sanitized);
        let out = run_powershell(&ps, PS_TIMEOUT)?;
        if !out.status.success() {
            let err_msg = ps_failure_message(&out);
            return Err(classify_windows_error(&err_msg, &abs, is_wps_running()));
        }
        let stdout = decode_ps_bytes(&out.stdout);
        parse_locate_phrase_output(&stdout)
    }

    fn locate_phrases(
        &self,
        doc_path: &Path,
        phrases: &[&str],
    ) -> Result<Vec<Option<PageLine>>, BridgeError> {
        if phrases.is_empty() {
            return Ok(Vec::new());
        }
        let (_staged_guard, abs, target_str, target_name) =
            prepare_windows_locate_target(doc_path)?;
        let sanitized: Vec<String> = phrases.iter().map(|p| sanitize_locate_query(p)).collect();
        if sanitized.iter().all(|s| s.is_empty()) {
            return Ok(vec![None; phrases.len()]);
        }

        let ps = build_locate_phrases_script(&target_str, &target_name, phrases);
        let timeout = Duration::from_secs(
            (PS_TIMEOUT.as_secs() + (phrases.len() as u64).saturating_mul(2)).min(120),
        );
        let out = run_powershell(&ps, timeout)?;
        if !out.status.success() {
            let err_msg = ps_failure_message(&out);
            return Err(classify_windows_error(&err_msg, &abs, is_wps_running()));
        }
        let stdout = decode_ps_bytes(&out.stdout);
        parse_locate_phrases_output(&stdout, phrases.len())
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

        let abs_doc = fs::canonicalize(doc_path).unwrap_or_else(|_| absolutize_path(doc_path));
        let abs_doc_str = clean_windows_path(&abs_doc);
        let abs_out = absolutize_path(out_pdf);
        let abs_out_str = clean_windows_path(&abs_out);
        if let Some(doc_name) = abs_doc.file_name().and_then(|n| n.to_str()) {
            let mut _staged_guard: Option<TempDirGuard> = None;
            let target = if is_doc_open_in_word(&abs_doc_str, doc_name) {
                Some((abs_doc_str.clone(), doc_name.to_string()))
            } else {
                match stage_docx_without_dirty_fields(&abs_doc) {
                    Ok(Some((guard, staged_path))) => {
                        _staged_guard = Some(guard);
                        let staged_abs = fs::canonicalize(&staged_path)
                            .unwrap_or_else(|_| absolutize_path(&staged_path));
                        let staged_str = clean_windows_path(&staged_abs);
                        let staged_name = staged_abs
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(doc_name)
                            .to_string();
                        Some((staged_str, staged_name))
                    }
                    Ok(None) => Some((abs_doc_str.clone(), doc_name.to_string())),
                    Err(_) => None,
                }
            };

            if let Some((target_str, target_name)) = target {
                let ps = build_export_pdf_script(&target_str, &target_name, &abs_out_str);
                if let Ok(out) = run_powershell(&ps, PS_EXPORT_TIMEOUT) {
                    let stdout = decode_ps_bytes(&out.stdout);
                    if out.status.success()
                        && stdout == "OK"
                        && fs::metadata(out_pdf).is_ok_and(|m| m.len() > 0)
                    {
                        return Ok(());
                    }
                }
            }
        }

        export_pdf_libreoffice(doc_path, out_pdf)?;
        if !fs::metadata(out_pdf).is_ok_and(|m| m.len() > 0) {
            return Err(BridgeError::Automation(format!(
                "exported PDF '{}' is missing or empty",
                out_pdf.display()
            )));
        }
        Ok(())
    }

    fn sync_fields(&self, doc_path: &Path) -> Result<FieldSyncBridgeReport, BridgeError> {
        if !doc_path.exists() {
            return Err(BridgeError::InvalidPath(doc_path.display().to_string()));
        }
        let abs_doc = fs::canonicalize(doc_path).unwrap_or_else(|_| absolutize_path(doc_path));
        let abs_str = clean_windows_path(&abs_doc);
        let doc_name = abs_doc
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?;

        let ps = build_sync_fields_script(&abs_str, doc_name);
        let out = run_powershell(&ps, PS_SYNC_TIMEOUT)?;
        if !out.status.success() {
            let err_msg = ps_failure_message(&out);
            return Err(classify_windows_error(&err_msg, &abs_doc, is_wps_running()));
        }
        let stdout = decode_ps_bytes(&out.stdout);
        let parts: Vec<&str> = stdout.split(',').collect();
        if parts.len() == 2 {
            if let (Ok(stories_updated), Ok(fields_updated)) = (
                parts[0].trim().parse::<usize>(),
                parts[1].trim().parse::<usize>(),
            ) {
                return Ok(FieldSyncBridgeReport {
                    updated_via: "windows_word_com".to_string(),
                    stories_updated,
                    fields_updated,
                    zotero_running: None,
                    notes: vec![
                        "Updated fields across StoryRanges via Word COM and saved".to_string(),
                    ],
                });
            }
        }
        Err(BridgeError::Automation(format!(
            "unexpected Windows COM sync_fields output: {stdout}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_powershell_single_quotes_and_strips_verbatim_prefix() {
        assert_eq!(escape_ps_single("O'Brien's doc"), "O''Brien''s doc");
        assert_eq!(
            escape_ps_single("' \u{2018} \u{2019} \u{201A} \u{201B}"),
            "'' \u{2018}\u{2018} \u{2019}\u{2019} \u{201A}\u{201A} \u{201B}\u{201B}"
        );
        assert_eq!(
            escape_ps_single("Earth\u{2019}s climate"),
            "Earth\u{2019}\u{2019}s climate"
        );
        assert_eq!(
            escape_ps_single("foo\u{2019}; Write-Output INJECTED #"),
            "foo\u{2019}\u{2019}; Write-Output INJECTED #"
        );
        let locate = build_locate_phrase_script(
            r"C:\docs\Earth’s climate.docx",
            "Earth’s climate.docx",
            "foo\u{2019}; Write-Output INJECTED #",
        );
        assert!(locate.contains("'foo\u{2019}\u{2019}; Write-Output INJECTED #'"));
        assert_eq!(
            clean_windows_path(Path::new(r"\\?\C:\docs\paper.docx")),
            r"C:\docs\paper.docx"
        );
        assert_eq!(
            clean_windows_path(Path::new(r"\\?\UNC\server\share\paper.docx")),
            r"\\server\share\paper.docx"
        );
    }

    #[test]
    fn all_powershell_scripts_include_utf8_prelude_and_safety_guards() {
        let s_live = build_is_live_script();
        assert!(s_live.starts_with(PS_UTF8_PRELUDE));

        let s_open = build_is_doc_open_script(r"C:\docs\paper.docx", "paper.docx");
        assert!(s_open.starts_with(PS_UTF8_PRELUDE));
        assert!(s_open.contains("NOT_OPEN"));
        assert!(s_open.contains("OPEN"));
        assert!(s_open.contains("$word.Documents"));

        let s_close = build_save_and_close_script(r"C:\OneDrive\paper.docx", "paper.docx");
        assert!(s_close.starts_with(PS_UTF8_PRELUDE));
        assert!(s_close.contains("$doc.ReadOnly"));
        assert!(s_close.contains("$doc.Saved"));
        assert!(s_close.contains("[string]::IsNullOrEmpty($doc.Path)"));
        assert!(s_close.contains("^https?://"));
        assert!(s_close.contains("WORDX_READONLY:"));
        assert!(s_close.contains("WORDX_ONEDRIVE_LOCK:"));
        assert!(s_close.contains("finally"));

        let s_reopen = build_reopen_script(r"C:\docs\paper.docx");
        assert!(s_reopen.starts_with(PS_UTF8_PRELUDE));
        assert!(s_reopen.contains("try { $word.Activate() } catch {}"));
        assert!(s_reopen.contains("exit 0"));
        assert!(s_reopen.contains("FinalReleaseComObject($word)"));

        let s_locate = build_locate_phrase_script(r"C:\docs\paper.docx", "paper.docx", "Fig. 1");
        assert!(s_locate.starts_with(PS_UTF8_PRELUDE));
        assert!(s_locate.contains("$wasOpen"));
        assert!(s_locate.contains("$created"));
        assert!(s_locate.contains("$doc.Close([ref]$closeOpt)"));
        assert!(s_locate.contains("$word.Quit([ref]$quitOpt)"));
        assert!(s_locate.contains("[Console]::Error.WriteLine($_.Exception.Message)"));
        assert!(s_locate.contains("finally"));

        let s_pdf =
            build_export_pdf_script(r"C:\docs\paper.docx", "paper.docx", r"C:\docs\out.pdf");
        assert!(s_pdf.starts_with(PS_UTF8_PRELUDE));
        assert!(s_pdf.contains("SaveAs2"));
        assert!(s_pdf.contains("$doc.Close([ref]$closeOpt)"));

        let s_sync = build_sync_fields_script(r"C:\docs\paper.docx", "paper.docx");
        assert!(s_sync.starts_with(PS_UTF8_PRELUDE));
        assert!(s_sync.contains("$doc.ReadOnly"));
        assert!(s_sync.contains("StoryRanges"));
        assert!(s_sync.contains("$doc.Close([ref]$closeOpt)"));

        for (label, script) in [
            ("save_and_close", &s_close),
            ("reopen", &s_reopen),
            ("locate_phrase", &s_locate),
            ("export_pdf", &s_pdf),
            ("sync_fields", &s_sync),
        ] {
            assert!(
                script.contains("$candidate.Documents"),
                "{label} missing COM liveness Documents check"
            );
            assert!(
                script.contains("$docs.Count"),
                "{label} missing COM liveness Documents.Count probe"
            );
            assert!(
                script.contains("FinalReleaseComObject($candidate)"),
                "{label} missing dead candidate RCW release"
            );
        }

        for (label, script) in [
            ("locate_phrase", &s_locate),
            ("export_pdf", &s_pdf),
            ("sync_fields", &s_sync),
        ] {
            assert!(
                script.contains("$preWordPids"),
                "{label} missing $preWordPids snapshot"
            );
            assert!(
                script.contains("$createdWordPids"),
                "{label} missing $createdWordPids tracking"
            );
            assert!(
                script.contains("$word.Quit([ref]$quitOpt)"),
                "{label} missing $word.Quit([ref]$quitOpt)"
            );
            assert!(
                script.contains("$word.Quit()"),
                "{label} missing late-bound $word.Quit() fallback"
            );
            assert!(
                !script.contains("$word.Quit(0)"),
                "{label} must not call bare $word.Quit(0) (PIA requires [ref]0)"
            );
            assert!(
                script.contains("FinalReleaseComObject($doc)"),
                "{label} missing FinalReleaseComObject($doc)"
            );
            assert!(
                script.contains("FinalReleaseComObject($word)"),
                "{label} missing FinalReleaseComObject($word)"
            );
            assert!(
                script.contains("$doc = $null"),
                "{label} missing $doc = $null"
            );
            assert!(
                script.contains("$word = $null"),
                "{label} missing $word = $null"
            );
            assert!(
                script.contains("[GC]::Collect()"),
                "{label} missing [GC]::Collect()"
            );
            assert!(
                script.contains("[GC]::WaitForPendingFinalizers()"),
                "{label} missing [GC]::WaitForPendingFinalizers()"
            );
            assert!(
                script.contains("Get-Process -Id $createdWordPids"),
                "{label} missing bounded created WINWORD.EXE teardown wait"
            );
        }
    }

    #[test]
    fn save_and_close_script_guards_save_on_saved_property() {
        let script = build_save_and_close_script(r"C:\OneDrive\paper.docx", "paper.docx");

        let readonly_idx = script
            .find("if ($doc.ReadOnly)")
            .expect("missing ReadOnly guard");
        let dirty_idx = script
            .find("if (-not $doc.Saved)")
            .expect("missing dirty Saved branch");
        assert!(
            readonly_idx < dirty_idx,
            "ReadOnly check must precede Saved check"
        );

        let else_idx = script[dirty_idx..]
            .find("} else {")
            .map(|rel| dirty_idx + rel)
            .expect("missing unmodified else branch");
        let closed_idx = script[else_idx..]
            .find("$result = 'CLOSED'")
            .map(|rel| else_idx + rel)
            .expect("missing CLOSED status assignment");

        let dirty_branch = &script[dirty_idx..else_idx];
        let clean_branch = &script[else_idx..closed_idx];

        assert!(
            dirty_branch.contains("[string]::IsNullOrEmpty($doc.Path)"),
            "dirty branch must guard Save() on non-empty Path: {dirty_branch}"
        );
        assert!(
            dirty_branch.contains("$doc.Save()"),
            "dirty branch must call $doc.Save(): {dirty_branch}"
        );
        assert!(
            dirty_branch.contains("WORDX_ONEDRIVE_LOCK:"),
            "dirty branch must preserve OneDrive lock handling: {dirty_branch}"
        );
        assert!(
            dirty_branch.contains("$closeOpt = -1")
                && dirty_branch.contains("$doc.Close([ref]$closeOpt)"),
            "dirty branch must close with [ref]$closeOpt = -1 (wdSaveChanges): {dirty_branch}"
        );
        assert!(
            dirty_branch.contains("$doc.Close(-1)") && dirty_branch.contains("$doc.Close()"),
            "dirty branch must keep late-bound Close fallbacks: {dirty_branch}"
        );
        assert!(
            !dirty_branch.contains("$closeOpt = 0") && !dirty_branch.contains("$doc.Close(0)"),
            "dirty branch must not pass wdDoNotSaveChanges: {dirty_branch}"
        );

        assert!(
            !clean_branch.contains("$doc.Save()"),
            "unmodified branch must not call $doc.Save(): {clean_branch}"
        );
        assert!(
            clean_branch.contains("$closeOpt = 0")
                && clean_branch.contains("$doc.Close([ref]$closeOpt)"),
            "unmodified branch must close with [ref]$closeOpt = 0 (wdDoNotSaveChanges): {clean_branch}"
        );
        assert!(
            clean_branch.contains("$doc.Close(0)") && clean_branch.contains("$doc.Close()"),
            "unmodified branch must keep late-bound Close fallbacks: {clean_branch}"
        );
        assert!(
            !clean_branch.contains("-1"),
            "unmodified branch must not pass wdSaveChanges (-1): {clean_branch}"
        );

        assert_eq!(script.matches("$doc.Save()").count(), 1);
        assert!(script.contains("finally {"));
        assert!(script.contains("FinalReleaseComObject($doc)"));
        assert!(script.contains("FinalReleaseComObject($word)"));
        assert!(script.contains("$doc = $null"));
        assert!(script.contains("$word = $null"));
        assert!(script.contains("[GC]::Collect()"));
        assert!(script.contains("[GC]::WaitForPendingFinalizers()"));
        assert!(!script.contains("$word.Quit"));
        assert!(!script.contains("New-Object -ComObject Word.Application"));
    }

    #[test]
    fn reopen_script_wraps_activate_and_sync_fields_guards_save_on_saved_property() {
        let reopen = build_reopen_script(r"C:\docs\paper.docx");
        assert!(
            reopen.contains("try { $word.Activate() } catch {}"),
            "reopen script must tolerate non-foreground Activate() COM failures: {reopen}"
        );

        let sync = build_sync_fields_script(r"C:\OneDrive\paper.docx", "paper.docx");
        assert!(
            sync.contains("if (-not [string]::IsNullOrEmpty($doc.Path) -and -not $doc.Saved)"),
            "sync_fields script must guard $doc.Save() on non-empty Path and -not $doc.Saved: {sync}"
        );
        assert_eq!(sync.matches("$doc.Save()").count(), 1);
    }

    #[test]
    fn decodes_utf8_bom_and_invalid_gbk_bytes_without_panics() {
        assert_eq!(decode_ps_bytes(b"\xEF\xBB\xBFLIVE\r\n"), "LIVE");
        assert_eq!(decode_ps_bytes("  实验样本 \n".as_bytes()), "实验样本");
        // Invalid GBK/CP936 bytes mixed with ASCII must never panic.
        let gbk = b"ERR: \xCE\xC4\xBC\xFE locked\r\n";
        let decoded = decode_ps_bytes(gbk);
        assert!(decoded.starts_with("ERR:"));
        assert!(decoded.ends_with("locked"));
        assert!(decoded.contains('\u{FFFD}'));
    }

    #[test]
    fn classifies_timeout_onedrive_readonly_and_wps_locks() {
        let onedrive_doc = Path::new(r"C:\Researcher\OneDrive\paper.docx");
        assert!(looks_like_onedrive_path(onedrive_doc));
        let locks = windows_lock_file_paths(onedrive_doc);
        assert_eq!(
            locks,
            vec![
                PathBuf::from(r"C:\Researcher\OneDrive\~$paper.docx"),
                PathBuf::from(r"C:\Researcher\OneDrive\.~paper.docx"),
            ]
        );

        let timeout_err = BridgeError::Automation(
            "Word automation timed out after 15s (dismiss any modal dialog in Microsoft Word)"
                .to_string(),
        );
        assert!(is_timeout_error(&timeout_err));

        let od_err =
            classify_windows_error("COM Error 0x800A141F: Save failed", onedrive_doc, false);
        assert!(matches!(od_err, BridgeError::Automation(ref m) if m.contains("OneDrive")));

        let wps_err =
            classify_windows_error("sharing violation", Path::new(r"C:\tmp\a.docx"), true);
        assert!(matches!(wps_err, BridgeError::Automation(ref m) if m.contains("wps.exe")));

        let ro_err = classify_windows_error(
            "WORDX_READONLY: Document 'a.docx' is open Read-Only",
            Path::new(r"C:\tmp\a.docx"),
            false,
        );
        assert!(matches!(ro_err, BridgeError::Automation(ref m) if m.contains("Read-Only")));
    }

    #[test]
    fn strips_w_dirty_from_fld_char_and_fld_simple_without_touching_unrelated_xml() {
        let input = r#"<w:document><w:body><w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r><w:r><w:fldChar w:dirty="1" w:fldCharType="separate"/></w:r><w:r><w:fldChar w:dirty="false" w:fldCharType="end"/></w:r><w:fldSimple w:instr="a > b" w:dirty="true"><w:r><w:t>w:dirty="true"</w:t></w:r></w:fldSimple><w:fldSimple w:dirty="1"/></w:p></w:body><!-- <w:fldChar w:dirty="true"/> --></w:document>"#;
        let stripped = strip_dirty_fields_xml(input).expect("should strip w:dirty");
        assert_eq!(
            stripped,
            r#"<w:document><w:body><w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:fldChar w:dirty="false" w:fldCharType="end"/></w:r><w:fldSimple w:instr="a > b"><w:r><w:t>w:dirty="true"</w:t></w:r></w:fldSimple><w:fldSimple/></w:p></w:body><!-- <w:fldChar w:dirty="true"/> --></w:document>"#
        );

        let clean = r#"<w:document><w:body><w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r></w:p></w:body></w:document>"#;
        assert!(strip_dirty_fields_xml(clean).is_none());
    }

    #[test]
    fn strips_update_fields_from_settings_xml_only() {
        let input = r#"<w:settings><w:zoom w:percent="100"/><w:updateFields w:val="true"/><w:defaultTabStop w:val="720"/></w:settings>"#;
        let stripped = strip_update_fields_xml(input).expect("should strip w:updateFields");
        assert_eq!(
            stripped,
            r#"<w:settings><w:zoom w:percent="100"/><w:defaultTabStop w:val="720"/></w:settings>"#
        );

        let paired = r#"<w:settings><!-- <w:updateFields w:val="true"/> --><w:updateFields w:val="1"></w:updateFields><w:zoom w:percent="90"/></w:settings>"#;
        let stripped_paired = strip_update_fields_xml(paired).expect("should strip paired element");
        assert_eq!(
            stripped_paired,
            r#"<w:settings><!-- <w:updateFields w:val="true"/> --><w:zoom w:percent="90"/></w:settings>"#
        );

        let clean = r#"<w:settings><w:zoom w:percent="100"/></w:settings>"#;
        assert!(strip_update_fields_xml(clean).is_none());
    }

    #[test]
    fn stages_docx_without_mutating_source_preserves_untouched_parts_and_cleans_up() {
        let src_dir = std::env::temp_dir().join(format!(
            "wordx-stage-src-{}",
            STAGED_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&src_dir).unwrap();
        let _src_guard = TempDirGuard(src_dir.clone());
        let src_docx = src_dir.join("manuscript.docx");

        let doc_xml = br#"<?xml version="1.0" encoding="UTF-8"?><w:document><w:body><w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r><w:fldSimple w:instr="PAGE" w:dirty="1"/></w:p></w:body></w:document>"#;
        let header_xml = br#"<w:hdr><w:p><w:r><w:fldChar w:dirty="true" w:fldCharType="begin"/></w:r></w:p></w:hdr>"#;
        let settings_xml =
            br#"<w:settings><w:zoom w:percent="100"/><w:updateFields w:val="true"/></w:settings>"#;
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
            writer.start_file("word/header1.xml", deflated).unwrap();
            writer.write_all(header_xml).unwrap();
            writer.start_file("word/settings.xml", deflated).unwrap();
            writer.write_all(settings_xml).unwrap();
            writer.start_file("word/styles.xml", deflated).unwrap();
            writer.write_all(styles_xml).unwrap();
            writer.start_file("word/media/image1.png", stored).unwrap();
            writer.write_all(media_bytes).unwrap();
            writer.finish().unwrap();
        }

        let orig_bytes = fs::read(&src_docx).unwrap();
        let (orig_styles_crc, orig_styles_comp, orig_media_crc, orig_media_comp) = {
            let mut ar =
                ZipArchive::new(BufReader::new(fs::File::open(&src_docx).unwrap())).unwrap();
            let styles = ar.by_name("word/styles.xml").unwrap();
            let (sc, sm) = (styles.crc32(), styles.compression());
            drop(styles);
            let media = ar.by_name("word/media/image1.png").unwrap();
            let (mc, mm) = (media.crc32(), media.compression());
            (sc, sm, mc, mm)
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
            assert!(staged_doc.contains(r#"<w:fldSimple w:instr="PAGE"/>"#));

            let mut staged_hdr = String::new();
            ar.by_name("word/header1.xml")
                .unwrap()
                .read_to_string(&mut staged_hdr)
                .unwrap();
            assert!(!staged_hdr.contains("w:dirty"));
            assert!(staged_hdr.contains(r#"<w:fldChar w:fldCharType="begin"/>"#));

            let mut staged_settings = String::new();
            ar.by_name("word/settings.xml")
                .unwrap()
                .read_to_string(&mut staged_settings)
                .unwrap();
            assert!(!staged_settings.contains("w:updateFields"));
            assert!(staged_settings.contains(r#"<w:zoom w:percent="100"/>"#));

            let mut staged_styles = Vec::new();
            let styles = ar.by_name("word/styles.xml").unwrap();
            assert_eq!(styles.crc32(), orig_styles_crc);
            assert_eq!(styles.compression(), orig_styles_comp);
            drop(styles);
            ar.by_name("word/styles.xml")
                .unwrap()
                .read_to_end(&mut staged_styles)
                .unwrap();
            assert_eq!(staged_styles, styles_xml);

            let mut staged_media = Vec::new();
            let media = ar.by_name("word/media/image1.png").unwrap();
            assert_eq!(media.crc32(), orig_media_crc);
            assert_eq!(media.compression(), orig_media_comp);
            drop(media);
            ar.by_name("word/media/image1.png")
                .unwrap()
                .read_to_end(&mut staged_media)
                .unwrap();
            assert_eq!(staged_media, media_bytes);
        }

        drop(stage_guard);
        assert!(!stage_dir.exists());
        assert!(!staged_docx.exists());
    }

    #[test]
    fn skips_staging_when_no_dirty_or_update_fields_present() {
        let src_dir = std::env::temp_dir().join(format!(
            "wordx-win-stage-clean-{}",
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
    fn locate_phrase_script_resets_find_state_sanitizes_and_caps_255_chars() {
        let script =
            build_locate_phrase_script(r"C:\docs\paper.docx", "paper.docx", "alpha\r\nbeta\tgamma");
        assert!(script.contains("$find.ClearFormatting()"));
        assert!(script.contains("$find.Forward = $true"));
        assert!(script.contains("$find.Wrap = 0"));
        assert!(script.contains("$find.MatchWildcards = $false"));
        assert!(script.contains("$result = 'NOT_FOUND'"));
        assert!(script.contains("$needle = 'alpha beta gamma'"));

        // Verify >255-char CJK and ASCII truncation in generated PowerShell script.
        let cjk_long = "全球变暖导致环流减弱".repeat(30); // 300 CJK chars
        let cjk_script = build_locate_phrase_script(r"C:\docs\paper.docx", "paper.docx", &cjk_long);
        let marker = "$needle = '";
        let start = cjk_script.find(marker).unwrap() + marker.len();
        let end = start + cjk_script[start..].find('\'').unwrap();
        assert_eq!(cjk_script[start..end].chars().count(), 200);

        let ascii_long = "circulation ".repeat(30); // 360 chars
        let ascii_script =
            build_locate_phrase_script(r"C:\docs\paper.docx", "paper.docx", &ascii_long);
        let a_start = ascii_script.find(marker).unwrap() + marker.len();
        let a_end = a_start + ascii_script[a_start..].find('\'').unwrap();
        let a_needle = &ascii_script[a_start..a_end];
        assert!(a_needle.chars().count() <= 200);
        assert!(a_needle.ends_with("circulation"));

        assert_eq!(parse_locate_phrase_output("NOT_FOUND\r\n").unwrap(), None);
        assert_eq!(
            parse_locate_phrase_output("4,19\r\n").unwrap(),
            Some(PageLine { page: 4, line: 19 })
        );
        assert!(matches!(
            parse_locate_phrase_output(""),
            Err(BridgeError::Automation(_))
        ));
    }

    #[test]
    fn locate_phrases_batch_script_and_parser_handle_multi_queries() {
        let script = build_locate_phrases_script(
            r"C:\docs\paper.docx",
            "paper.docx",
            &["first\nclause", "O'Brien\tref", ""],
        );
        assert!(script.contains("$queries = @('first clause', 'O''Brien ref', '')"));
        assert!(script.contains("$find.ClearFormatting()"));
        assert!(script.contains("$find.Forward = $true"));
        assert!(script.contains("$find.Wrap = 0"));
        assert!(script.contains("$find.MatchWildcards = $false"));
        assert!(script.contains("${qi}:FOUND:$page,$line"));
        assert!(script.contains("${qi}:NOT_FOUND"));

        let parsed =
            parse_locate_phrases_output("0:FOUND:3,11\r\n1:NOT_FOUND\r\n2:NOT_FOUND\r\n", 3)
                .unwrap();
        assert_eq!(
            parsed,
            vec![Some(PageLine { page: 3, line: 11 }), None, None]
        );
        assert!(matches!(
            parse_locate_phrases_output("0:FOUND:3,11\r\n", 2),
            Err(BridgeError::Automation(_))
        ));
    }
}
