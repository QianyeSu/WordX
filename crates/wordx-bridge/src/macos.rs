use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crate::{BridgeError, PageLine, WordBridge};

pub struct MacOsWordBridge;

fn escape_applescript(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn lock_file_path(doc_path: &Path) -> Option<std::path::PathBuf> {
    let parent = doc_path.parent()?;
    let name = doc_path.file_name()?.to_str()?;
    Some(parent.join(format!("~${name}")))
}

impl WordBridge for MacOsWordBridge {
    fn is_live(&self) -> bool {
        let out = Command::new("pgrep")
            .args(["-x", "Microsoft Word"])
            .output();
        matches!(out, Ok(o) if o.status.success())
    }

    fn save_and_close(&self, doc_path: &Path) -> Result<bool, BridgeError> {
        if !self.is_live() {
            return Ok(false);
        }
        let doc_name = doc_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?;
        let escaped = escape_applescript(doc_name);

        let script = format!(
            r#"tell application "Microsoft Word"
    try
        if (get name of every document) contains "{escaped}" then
            save (document "{escaped}")
            close (document "{escaped}") saving yes
            return "CLOSED"
        else
            return "NOT_OPEN"
        end if
    on error errMsg
        return "ERR:" & errMsg
    end try
end tell"#
        );

        let out = Command::new("osascript").args(["-e", &script]).output()?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if let Some(err) = stdout.strip_prefix("ERR:") {
            return Err(BridgeError::Automation(err.to_string()));
        }

        let was_open = stdout == "CLOSED";
        if was_open {
            // Wait up to 3s for Word's ~$ lock file to disappear cleanly.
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
        let abs = std::fs::canonicalize(doc_path).unwrap_or_else(|_| doc_path.to_path_buf());
        let escaped = escape_applescript(&abs.display().to_string());
        let script = format!(
            r#"tell application "Microsoft Word"
    try
        open POSIX file "{escaped}"
        activate
        return "OK"
    on error errMsg
        return "ERR:" & errMsg
    end try
end tell"#
        );
        let out = Command::new("osascript").args(["-e", &script]).output()?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if let Some(err) = stdout.strip_prefix("ERR:") {
            return Err(BridgeError::Automation(err.to_string()));
        }
        Ok(())
    }

    fn locate_phrase(&self, doc_path: &Path, phrase: &str) -> Result<Option<PageLine>, BridgeError> {
        let abs = std::fs::canonicalize(doc_path).unwrap_or_else(|_| doc_path.to_path_buf());
        let doc_name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| BridgeError::InvalidPath(doc_path.display().to_string()))?;
        let escaped_name = escape_applescript(doc_name);
        let escaped_path = escape_applescript(&abs.display().to_string());
        let escaped_phrase = escape_applescript(phrase);

        let script = format!(
            r#"tell application "Microsoft Word"
    if not ((get name of every document) contains "{escaped_name}") then
        open POSIX file "{escaped_path}"
    end if
    tell document "{escaped_name}"
        set myRange to create range start 0 end 0
        select myRange
    end tell
    set sel to selection
    set myFind to find object of sel
    set content of myFind to "{escaped_phrase}"
    set found to execute find myFind
    if found is false then
        return "NOT_FOUND"
    end if
    set pageNum to (get selection information sel information type active end page number)
    set lineNum to (get selection information sel information type first character line number)
    return (pageNum as string) & "," & (lineNum as string)
end tell"#
        );

        let out = Command::new("osascript").args(["-e", &script]).output()?;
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
            "unexpected osascript locate output: {stdout}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_applescript_and_resolves_word_lock_file() {
        assert_eq!(
            escape_applescript(r#"a"b\c"#),
            r#"a\"b\\c"#
        );
        let lock = lock_file_path(Path::new("/tmp/manuscript.docx")).unwrap();
        assert_eq!(lock, Path::new("/tmp/~$manuscript.docx"));
    }
}
