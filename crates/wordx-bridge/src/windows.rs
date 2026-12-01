use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use crate::{
    BridgeError, FieldSyncBridgeReport, PageLine, WordBridge, absolutize_path,
    export_pdf_libreoffice, run_command_with_timeout,
};

pub struct WindowsWordBridge;

fn escape_ps_single(s: &str) -> String {
    s.replace('\'', "''")
}

fn clean_windows_path(path: &Path) -> String {
    let raw = path.display().to_string();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        raw
    }
}

impl WordBridge for WindowsWordBridge {
    fn is_live(&self) -> bool {
        let out = Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "try { [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application') | Out-Null; 'LIVE' } catch { 'NONE' }",
            ])
            .stdin(Stdio::null())
            .output();
        matches!(out, Ok(o) if String::from_utf8_lossy(&o.stdout).trim() == "LIVE")
    }

    fn save_and_close(&self, doc_path: &Path) -> Result<bool, BridgeError> {
        let abs = fs::canonicalize(doc_path).unwrap_or_else(|_| absolutize_path(doc_path));
        let abs_str = clean_windows_path(&abs);
        let name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?;
        let ps = format!(
            r#"
$ErrorActionPreference = 'Stop'
try {{ $word = [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application') }} catch {{ Write-Output 'NOT_OPEN'; exit 0 }}
$targetFull = '{full_path}'
$targetName = '{name}'
$closed = $false
foreach ($d in @($word.Documents)) {{
    if ($d.FullName -eq $targetFull) {{
        $d.Save()
        $d.Close()
        $closed = $true
    }}
}}
if (-not $closed) {{
    foreach ($d in @($word.Documents)) {{
        if ([string]::IsNullOrEmpty($d.Path) -and $d.Name -eq $targetName) {{
            $d.Save()
            $d.Close()
            $closed = $true
        }}
    }}
}}
if ($closed) {{ Write-Output 'CLOSED' }} else {{ Write-Output 'NOT_OPEN' }}
"#,
            full_path = escape_ps_single(&abs_str),
            name = escape_ps_single(name)
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(BridgeError::Automation(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        let was_open = String::from_utf8_lossy(&out.stdout).trim() == "CLOSED";
        if was_open {
            thread::sleep(Duration::from_millis(300));
        }
        Ok(was_open)
    }

    fn reopen(&self, doc_path: &Path) -> Result<(), BridgeError> {
        let abs = fs::canonicalize(doc_path).unwrap_or_else(|_| absolutize_path(doc_path));
        let abs_str = clean_windows_path(&abs);
        let ps = format!(
            r#"
$ErrorActionPreference = 'Stop'
try {{ $word = [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application') }} catch {{ $word = New-Object -ComObject Word.Application }}
$word.Visible = $true
$word.Documents.Open('{path}') | Out-Null
$word.Activate()
"#,
            path = escape_ps_single(&abs_str)
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(BridgeError::Automation(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        Ok(())
    }

    fn locate_phrase(&self, doc_path: &Path, phrase: &str) -> Result<Option<PageLine>, BridgeError> {
        let abs = fs::canonicalize(doc_path).unwrap_or_else(|_| absolutize_path(doc_path));
        let abs_str = clean_windows_path(&abs);
        let name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?;
        let ps = format!(
            r#"
$ErrorActionPreference = 'Stop'
try {{ $word = [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application') }} catch {{ $word = New-Object -ComObject Word.Application }}
$targetFull = '{path}'
$targetName = '{name}'
$doc = $null
foreach ($d in @($word.Documents)) {{ if ($d.FullName -eq $targetFull) {{ $doc = $d; break }} }}
if ($null -eq $doc) {{
    foreach ($d in @($word.Documents)) {{ if ([string]::IsNullOrEmpty($d.Path) -and $d.Name -eq $targetName) {{ $doc = $d; break }} }}
}}
if ($null -eq $doc) {{ $doc = $word.Documents.Open('{path}') }}
$rng = $doc.Range(0, 0)
$find = $rng.Find
$find.Text = '{phrase}'
if (-not $find.Execute()) {{ Write-Output 'NOT_FOUND'; exit 0 }}
$page = $rng.Information(3)
$line = $rng.Information(10)
Write-Output "$page,$line"
"#,
            name = escape_ps_single(name),
            path = escape_ps_single(&abs_str),
            phrase = escape_ps_single(phrase),
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(BridgeError::Automation(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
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
            let ps = format!(
                r#"
$ErrorActionPreference = 'Stop'
$created = $false
try {{ $word = [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application') }}
catch {{ $word = New-Object -ComObject Word.Application; $created = $true }}
$targetFull = '{doc_path}'
$targetName = '{name}'
$doc = $null
$wasOpen = $false
foreach ($d in @($word.Documents)) {{ if ($d.FullName -eq $targetFull) {{ $doc = $d; $wasOpen = $true; break }} }}
if ($null -eq $doc) {{
    foreach ($d in @($word.Documents)) {{ if ([string]::IsNullOrEmpty($d.Path) -and $d.Name -eq $targetName) {{ $doc = $d; $wasOpen = $true; break }} }}
}}
if ($null -eq $doc) {{ $doc = $word.Documents.Open('{doc_path}', $false, $true) }}
$doc.SaveAs2('{out_pdf}', 17)
if (-not $wasOpen) {{ $doc.Close($false) }}
if ($created) {{ $word.Quit() }}
Write-Output 'OK'
"#,
                name = escape_ps_single(doc_name),
                doc_path = escape_ps_single(&abs_doc_str),
                out_pdf = escape_ps_single(&abs_out_str),
            );

            if let Ok(out) = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
                .stdin(Stdio::null())
                .output()
            {
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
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

        let ps = format!(
            r#"
$ErrorActionPreference = 'Stop'
$created = $false
try {{ $word = [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application') }}
catch {{ $word = New-Object -ComObject Word.Application; $created = $true }}
$targetFull = '{doc_path}'
$targetName = '{name}'
$doc = $null
$wasOpen = $false
foreach ($d in @($word.Documents)) {{ if ($d.FullName -eq $targetFull) {{ $doc = $d; $wasOpen = $true; break }} }}
if ($null -eq $doc) {{
    foreach ($d in @($word.Documents)) {{ if ([string]::IsNullOrEmpty($d.Path) -and $d.Name -eq $targetName) {{ $doc = $d; $wasOpen = $true; break }} }}
}}
if ($null -eq $doc) {{ $doc = $word.Documents.Open('{doc_path}') }}
$stories = 0
$fields = 0
foreach ($sr in $doc.StoryRanges) {{
    $cur = $sr
    while ($null -ne $cur) {{
        $stories++
        $fields += $cur.Fields.Count
        $cur.Fields.Update() | Out-Null
        $cur = $cur.NextStoryRange
    }}
}}
$doc.Save()
if (-not $wasOpen) {{ $doc.Close($false) }}
if ($created) {{ $word.Quit() }}
Write-Output "$stories,$fields"
"#,
            doc_path = escape_ps_single(&abs_str),
            name = escape_ps_single(doc_name),
        );

        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &ps]);
        let out = run_command_with_timeout(cmd, Duration::from_secs(20)).map_err(|e| match e {
            BridgeError::Io(io_err) if io_err.kind() == std::io::ErrorKind::NotFound => {
                BridgeError::NotAvailable("PowerShell Word COM bridge unavailable".to_string())
            }
            other => other,
        })?;
        if !out.status.success() {
            let stderr = std::str::from_utf8(&out.stderr).unwrap_or("powershell failed").trim();
            return Err(BridgeError::Automation(stderr.to_string()));
        }
        let stdout = std::str::from_utf8(&out.stdout)
            .map_err(|e| BridgeError::Automation(format!("non-UTF-8 COM sync output: {e}")))?
            .trim();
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
                    notes: vec!["Updated fields across StoryRanges via Word COM and saved".to_string()],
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
    }
}
