use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
        let find_block = applescript_find_doc_block(&abs, &raw_abs, doc_name);

        let script = format!(
            r#"with timeout of {OSASCRIPT_TIMEOUT_SECS} seconds
    tell application "Microsoft Word"
        try
{find_block}
            if targetDoc is not missing value then
                save targetDoc
                close targetDoc saving yes
                return "CLOSED"
            else
                return "NOT_OPEN"
            end if
        on error errMsg
            return "ERR:" & errMsg
        end try
    end tell
end timeout"#
        );

        let out = run_osascript(&script)?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if let Some(err) = stdout.strip_prefix("ERR:") {
            return Err(BridgeError::Automation(err.to_string()));
        }

        let was_open = stdout == "CLOSED";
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
        let find_block = applescript_find_doc_block(&abs, &raw_abs, doc_name);

        // Open via LaunchServices first if Word isn't running or doesn't have it open.
        if !self.is_live()
            || !wait_until_doc_open(&abs, &raw_abs, doc_name, Duration::from_millis(400))
        {
            launch_services_open(&abs)?;
            let _ = wait_until_doc_open(&abs, &raw_abs, doc_name, Duration::from_secs(4));
        }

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
                return "NOT_FOUND"
            end if
            set pageNum to (get selection information sel information type active end page number)
            set lineNum to (get selection information sel information type first character line number)
            return (pageNum as string) & "," & (lineNum as string)
        on error errMsg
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
                if !was_already_open {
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
                }

                if word_err.is_none() {
                    let find_block = applescript_find_doc_block(&abs_doc, &raw_abs, doc_name);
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
            return "ERR:" & errMsg
        end try
    end tell
end timeout"#
                        );

                        match run_osascript(&script) {
                            Ok(out) => {
                                let stdout =
                                    String::from_utf8_lossy(&out.stdout).trim().to_string();
                                if out.status.success() && stdout == "OK" && tmp_pdf.exists() {
                                    move_file_cross_fs(&tmp_pdf, out_pdf)?;
                                    return Ok(());
                                }
                                if let Some(msg) = stdout.strip_prefix("ERR:") {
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
            Ok(()) => Ok(()),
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
}
