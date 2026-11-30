use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

use crate::{BridgeError, PageLine, WordBridge};

pub struct WindowsWordBridge;

fn escape_ps_single(s: &str) -> String {
    s.replace('\'', "''")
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
            .output();
        matches!(out, Ok(o) if String::from_utf8_lossy(&o.stdout).trim() == "LIVE")
    }

    fn save_and_close(&self, doc_path: &Path) -> Result<bool, BridgeError> {
        let abs = std::fs::canonicalize(doc_path).unwrap_or_else(|_| doc_path.to_path_buf());
        let name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?;
        let ps = format!(
            r#"
$ErrorActionPreference = 'Stop'
try {{ $word = [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application') }} catch {{ Write-Output 'NOT_OPEN'; exit 0 }}
$target = '{name}'
$closed = $false
foreach ($d in @($word.Documents)) {{
    if ($d.Name -eq $target) {{
        $d.Save()
        $d.Close()
        $closed = $true
    }}
}}
if ($closed) {{ Write-Output 'CLOSED' }} else {{ Write-Output 'NOT_OPEN' }}
"#,
            name = escape_ps_single(name)
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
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
        let abs = std::fs::canonicalize(doc_path).unwrap_or_else(|_| doc_path.to_path_buf());
        let ps = format!(
            r#"
$ErrorActionPreference = 'Stop'
try {{ $word = [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application') }} catch {{ $word = New-Object -ComObject Word.Application }}
$word.Visible = $true
$word.Documents.Open('{path}') | Out-Null
$word.Activate()
"#,
            path = escape_ps_single(&abs.display().to_string())
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .output()?;
        if !out.status.success() {
            return Err(BridgeError::Automation(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        Ok(())
    }

    fn locate_phrase(&self, doc_path: &Path, phrase: &str) -> Result<Option<PageLine>, BridgeError> {
        let abs = std::fs::canonicalize(doc_path).unwrap_or_else(|_| doc_path.to_path_buf());
        let name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?;
        let ps = format!(
            r#"
$ErrorActionPreference = 'Stop'
try {{ $word = [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application') }} catch {{ $word = New-Object -ComObject Word.Application }}
$doc = $null
foreach ($d in @($word.Documents)) {{ if ($d.Name -eq '{name}') {{ $doc = $d; break }} }}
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
            path = escape_ps_single(&abs.display().to_string()),
            phrase = escape_ps_single(phrase),
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_powershell_single_quotes() {
        assert_eq!(escape_ps_single("O'Brien's doc"), "O''Brien''s doc");
    }
}
