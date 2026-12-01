#[cfg(target_os = "windows")]
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::process::{Command, Output};
#[cfg(target_os = "windows")]
use std::thread;
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};

use crate::BridgeError;
#[cfg(target_os = "windows")]
use crate::{
    FieldSyncBridgeReport, PageLine, WordBridge, absolutize_path, export_pdf_libreoffice,
    run_command_with_timeout,
};

#[cfg(target_os = "windows")]
pub struct WindowsWordBridge;

pub(crate) const PS_UTF8_PRELUDE: &str = "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8;";

#[cfg(target_os = "windows")]
const PS_LIVE_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(target_os = "windows")]
const PS_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(target_os = "windows")]
const PS_SYNC_TIMEOUT: Duration = Duration::from_secs(20);
#[cfg(target_os = "windows")]
const PS_EXPORT_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(target_os = "windows")]
const LOCK_RELEASE_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) fn escape_ps_single(s: &str) -> String {
    s.replace('\'', "''")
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
                if valid_len > 0 {
                    if let Ok(v) = std::str::from_utf8(&slice[..valid_len]) {
                        out.push_str(v);
                    }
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
        "{PS_UTF8_PRELUDE}\ntry {{ [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application') | Out-Null; Write-Output 'LIVE' }} catch {{ Write-Output 'NONE' }}"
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

pub(crate) fn build_save_and_close_script(abs_str: &str, name: &str) -> String {
    let acquire_block = ps_acquire_word_block(false);
    format!(
        r#"{PS_UTF8_PRELUDE}
$ErrorActionPreference = 'Stop'
$word = $null
{acquire_block}
if ($null -eq $word) {{ Write-Output 'NOT_OPEN'; exit 0 }}
$targetFull = '{full_path}'
$targetName = '{name}'
$doc = $null
{find_block}
if ($null -eq $doc) {{ Write-Output 'NOT_OPEN'; exit 0 }}
if ($doc.ReadOnly) {{
    throw "WORDX_READONLY: Document '$($doc.Name)' is open Read-Only in Word (dismiss Protected View or unlock the file before saving)."
}}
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
$doc.Close()
Write-Output 'CLOSED'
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
{acquire_block}
$word.Visible = $true
$word.Documents.Open('{path}') | Out-Null
$word.Activate()
"#,
        path = escape_ps_single(abs_str)
    )
}

fn ps_com_finally_block(extra_vars_to_null: &str) -> String {
    format!(
        r#"finally {{
    {extra_vars_to_null}if (-not $wasOpen -and $null -ne $doc) {{ try {{ $doc.Close(0) }} catch {{}} }}
    if ($null -ne $doc) {{ try {{ [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($doc) }} catch {{}}; $doc = $null }}
    if ($created -and $null -ne $word) {{ try {{ $word.Quit([ref]0) }} catch {{ try {{ $word.Quit() }} catch {{}} }} }}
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
try {{
    {acquire_block}
    $targetFull = '{path}'
    $targetName = '{name}'
    {find_block}
    if ($null -eq $doc) {{ $doc = $word.Documents.Open('{path}', $false, $true) }}
    $rng = $doc.Range(0, 0)
    $find = $rng.Find
    $find.Text = '{phrase}'
    if ($find.Execute()) {{
        $page = $rng.Information(3)
        $line = $rng.Information(10)
        $result = "$page,$line"
    }}
}} {finally_block}
Write-Output $result
"#,
        name = escape_ps_single(name),
        path = escape_ps_single(abs_str),
        phrase = escape_ps_single(phrase),
        find_block = ps_find_doc_block(true),
    )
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
    if (-not [string]::IsNullOrEmpty($doc.Path)) {{
        $doc.Save()
    }}
}} {finally_block}
Write-Output "$stories,$fields"
"#,
        doc_path = escape_ps_single(abs_str),
        name = escape_ps_single(doc_name),
        find_block = ps_find_doc_block(true),
    )
}

#[cfg(target_os = "windows")]
fn run_powershell(script: &str, timeout: Duration) -> Result<Output, BridgeError> {
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    run_command_with_timeout(cmd, timeout).map_err(|e| match e {
        BridgeError::Io(io_err) if io_err.kind() == std::io::ErrorKind::NotFound => {
            BridgeError::NotAvailable("PowerShell Word COM bridge unavailable".to_string())
        }
        other => other,
    })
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
            let err_msg = decode_ps_bytes(&out.stderr);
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
            let err_msg = decode_ps_bytes(&out.stderr);
            return Err(classify_windows_error(&err_msg, &abs, is_wps_running()));
        }
        Ok(())
    }

    fn locate_phrase(
        &self,
        doc_path: &Path,
        phrase: &str,
    ) -> Result<Option<PageLine>, BridgeError> {
        let abs = fs::canonicalize(doc_path).unwrap_or_else(|_| absolutize_path(doc_path));
        let abs_str = clean_windows_path(&abs);
        let name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?;
        let ps = build_locate_phrase_script(&abs_str, name, phrase);
        let out = run_powershell(&ps, PS_TIMEOUT)?;
        if !out.status.success() {
            let err_msg = decode_ps_bytes(&out.stderr);
            return Err(classify_windows_error(&err_msg, &abs, is_wps_running()));
        }
        let stdout = decode_ps_bytes(&out.stdout);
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
            "unexpected COM locate output: {stdout}"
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

        let abs_doc = fs::canonicalize(doc_path).unwrap_or_else(|_| absolutize_path(doc_path));
        let abs_doc_str = clean_windows_path(&abs_doc);
        let abs_out = absolutize_path(out_pdf);
        let abs_out_str = clean_windows_path(&abs_out);
        if let Some(doc_name) = abs_doc.file_name().and_then(|n| n.to_str()) {
            let ps = build_export_pdf_script(&abs_doc_str, doc_name, &abs_out_str);
            if let Ok(out) = run_powershell(&ps, PS_EXPORT_TIMEOUT) {
                let stdout = decode_ps_bytes(&out.stdout);
                if out.status.success() && stdout == "OK" && out_pdf.exists() {
                    return Ok(());
                }
            }
        }

        export_pdf_libreoffice(doc_path, out_pdf)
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
            let err_msg = decode_ps_bytes(&out.stderr);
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

        let s_close = build_save_and_close_script(r"C:\OneDrive\paper.docx", "paper.docx");
        assert!(s_close.starts_with(PS_UTF8_PRELUDE));
        assert!(s_close.contains("$doc.ReadOnly"));
        assert!(s_close.contains("[string]::IsNullOrEmpty($doc.Path)"));
        assert!(s_close.contains("^https?://"));
        assert!(s_close.contains("WORDX_READONLY:"));
        assert!(s_close.contains("WORDX_ONEDRIVE_LOCK:"));

        let s_reopen = build_reopen_script(r"C:\docs\paper.docx");
        assert!(s_reopen.starts_with(PS_UTF8_PRELUDE));

        let s_locate = build_locate_phrase_script(r"C:\docs\paper.docx", "paper.docx", "Fig. 1");
        assert!(s_locate.starts_with(PS_UTF8_PRELUDE));
        assert!(s_locate.contains("$wasOpen"));
        assert!(s_locate.contains("$created"));
        assert!(s_locate.contains("$doc.Close(0)"));
        assert!(s_locate.contains("$word.Quit([ref]0)"));
        assert!(s_locate.contains("finally"));

        let s_pdf =
            build_export_pdf_script(r"C:\docs\paper.docx", "paper.docx", r"C:\docs\out.pdf");
        assert!(s_pdf.starts_with(PS_UTF8_PRELUDE));
        assert!(s_pdf.contains("SaveAs2"));
        assert!(s_pdf.contains("$doc.Close(0)"));

        let s_sync = build_sync_fields_script(r"C:\docs\paper.docx", "paper.docx");
        assert!(s_sync.starts_with(PS_UTF8_PRELUDE));
        assert!(s_sync.contains("$doc.ReadOnly"));
        assert!(s_sync.contains("StoryRanges"));
        assert!(s_sync.contains("$doc.Close(0)"));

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
                script.contains("$word.Quit([ref]0)"),
                "{label} missing $word.Quit([ref]0)"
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
}
