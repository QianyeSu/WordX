use std::fs;
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "macos", all(unix, test)))]
use std::process::Command;
#[cfg(target_os = "macos")]
use std::process::{Output, Stdio};
#[cfg(target_os = "macos")]
use std::thread;
#[cfg(any(target_os = "macos", all(unix, test)))]
use std::time::{Duration, Instant};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::dirty::stage_docx_without_dirty_fields;
#[cfg(any(target_os = "macos", all(unix, test)))]
use crate::run_command_with_timeout;
use crate::{
    BridgeError, FieldSyncBridgeReport, PageLine, TempDirGuard, absolutize_path,
    sanitize_locate_query, truncate_at_word_or_char_boundary,
};
#[cfg(target_os = "macos")]
use crate::{WordBridge, export_pdf_libreoffice, move_file_cross_fs};

#[cfg(target_os = "macos")]
pub struct MacOsWordBridge;

const OSASCRIPT_TIMEOUT_SECS: u64 = 15;
const APPLE_EVENT_1708_RETRY_CHARS: usize = 32;
#[cfg(target_os = "macos")]
const DOC_OPEN_POLL_INTERVAL_MS: u64 = 150;
#[cfg(target_os = "macos")]
const DOC_OPEN_INITIAL_WAIT: Duration = Duration::from_secs(6);
#[cfg(target_os = "macos")]
const DOC_OPEN_RETRY_WAIT: Duration = Duration::from_secs(4);
#[cfg(target_os = "macos")]
const LOCK_FILE_SETTLE_WAIT: Duration = Duration::from_millis(800);
const EXPORT_PDF_LOOKUP_ATTEMPTS: usize = 6;
const EXPORT_PDF_LOOKUP_DELAY_SECS: &str = "0.2";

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

/// Formats a string as an AppleScript expression. Pure ASCII uses a quoted string
/// literal; any non-ASCII text (such as CJK) is encoded as big-endian UTF-16 inside
/// `(«data utxt...» as Unicode text)` so `osascript` always sends lossless `utxt`.
pub(crate) fn applescript_string_expr(s: &str) -> String {
    if s.is_ascii() {
        return format!("\"{}\"", escape_applescript(s));
    }
    let mut hex = String::with_capacity(s.encode_utf16().count() * 4);
    for ch in s.chars() {
        if ch.is_control() && !matches!(ch, '\r' | '\n' | '\t') {
            continue;
        }
        let mut buf = [0u16; 2];
        for unit in ch.encode_utf16(&mut buf) {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{unit:04X}");
        }
    }
    if hex.is_empty() {
        "\"\"".to_string()
    } else {
        format!("(«data utxt{hex}» as Unicode text)")
    }
}

fn macos_lock_file_paths(doc_path: &Path) -> Vec<PathBuf> {
    let Some(parent) = doc_path.parent() else {
        return Vec::new();
    };
    let Some(name) = doc_path.file_name().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    crate::word_lock_file_names(name)
        .into_iter()
        .map(|lock_name| parent.join(lock_name))
        .collect()
}

#[cfg(test)]
fn lock_file_path(doc_path: &Path) -> Option<PathBuf> {
    macos_lock_file_paths(doc_path).into_iter().next()
}

#[cfg(target_os = "macos")]
struct TempFileGuard(PathBuf);

#[cfg(target_os = "macos")]
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.0.exists() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

#[cfg(target_os = "macos")]
fn run_osascript(script: &str) -> Result<Output, BridgeError> {
    run_osascript_with_timeout(script, Duration::from_secs(OSASCRIPT_TIMEOUT_SECS + 2))
}

#[cfg(target_os = "macos")]
fn run_osascript_with_timeout(script: &str, timeout: Duration) -> Result<Output, BridgeError> {
    let mut cmd = Command::new("osascript");
    cmd.args(["-e", script]);
    run_command_with_timeout(cmd, timeout)
}

#[cfg(target_os = "macos")]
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
/// (POSIX path comparison, resolving aliases/symlinks) first, then folder+name,
/// avoiding basename collisions and tolerating concurrent document list shifts.
fn applescript_find_doc_block(abs_path: &Path, raw_abs: &Path, doc_name: &str) -> String {
    let expr_p1 = applescript_string_expr(&abs_path.display().to_string());
    let expr_p2 = applescript_string_expr(&raw_abs.display().to_string());
    let expr_name = applescript_string_expr(doc_name);
    format!(
        r#"        set targetDoc to missing value
        set targetPosix1 to {expr_p1}
        set targetPosix2 to {expr_p2}
        set targetName to {expr_name}
        set docCount to (count of documents)
        repeat with i from 1 to docCount
            try
                set d to document i
                set fnText to ""
                try
                    set fnText to (full name of d) as text
                end try
                set fnPosix to ""
                if fnText is not "" then
                    if fnText starts with "/" then
                        try
                            set fnPosix to POSIX path of ((POSIX file fnText) as alias)
                        on error
                            set fnPosix to fnText
                        end try
                    else
                        try
                            set fnPosix to POSIX path of (fnText as alias)
                        end try
                    end if
                end if
                if fnPosix is not "" and (fnPosix is targetPosix1 or fnPosix is targetPosix2) then
                    set targetDoc to d
                    exit repeat
                else if fnText is targetPosix1 or fnText is targetPosix2 then
                    set targetDoc to d
                    exit repeat
                end if
            end try
        end repeat
        if targetDoc is missing value then
            repeat with i from 1 to docCount
                try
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
                            if dPath ends with "/" then
                                set joinedPosix to dPath & dName
                            else
                                set joinedPosix to dPath & "/" & dName
                            end if
                            if dPath ends with ":" then
                                set joinedHfs to dPath & dName
                            else
                                set joinedHfs to dPath & ":" & dName
                            end if
                            if joinedPosix is targetPosix1 or joinedPosix is targetPosix2 or fnText is targetPosix1 or fnText is targetPosix2 then
                                set targetDoc to d
                                exit repeat
                            end if
                            if joinedPosix starts with "/" then
                                try
                                    set resolvedPosix to POSIX path of ((POSIX file joinedPosix) as alias)
                                    if resolvedPosix is targetPosix1 or resolvedPosix is targetPosix2 then
                                        set targetDoc to d
                                        exit repeat
                                    end if
                                end try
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
                end try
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportPdfFailureKind {
    PermissionDenied,
    DocumentLookupTimeout,
    Other,
}

pub(crate) fn is_tcc_permission_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    msg.contains("-1743")
        || msg.contains("-1744")
        || msg.contains("-10004")
        || lower.contains("not authorized")
        || lower.contains("not authorised")
        || lower.contains("erraeeventnotpermitted")
        || lower.contains("privilege violation")
        || lower.contains("operation not permitted")
        || lower.contains("permission denied")
        || lower.contains("access denied")
        || msg.contains("未授权")
        || msg.contains("没有权限")
}

pub(crate) fn is_doc_lookup_timeout_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("document could not be located in microsoft word")
        || lower.contains("document not open in microsoft word")
        || lower.contains("timed out waiting for document")
        || lower.contains("could not be located in microsoft word")
}

pub(crate) fn classify_export_pdf_error(msg: &str) -> ExportPdfFailureKind {
    if is_tcc_permission_error(msg) {
        ExportPdfFailureKind::PermissionDenied
    } else if is_doc_lookup_timeout_error(msg) {
        ExportPdfFailureKind::DocumentLookupTimeout
    } else {
        ExportPdfFailureKind::Other
    }
}

pub(crate) fn format_export_pdf_fallback_error(word_err: &str) -> String {
    match classify_export_pdf_error(word_err) {
        ExportPdfFailureKind::PermissionDenied => format!(
            "Microsoft Word PDF export failed ({word_err}) and LibreOffice is unavailable. Grant Automation/Files permission for Microsoft Word in System Settings > Privacy & Security, or install LibreOffice."
        ),
        ExportPdfFailureKind::DocumentLookupTimeout => format!(
            "Microsoft Word PDF export failed ({word_err}) and LibreOffice is unavailable. Microsoft Word did not surface the opened document before the lookup timeout (Automation permissions appear intact). Retry the export, dismiss any modal dialog in Microsoft Word, or install LibreOffice."
        ),
        ExportPdfFailureKind::Other => format!(
            "Microsoft Word PDF export failed ({word_err}) and LibreOffice is unavailable. Check that Microsoft Word can open and export the document without modal dialogs, or install LibreOffice."
        ),
    }
}

pub(crate) fn build_wait_doc_open_script(abs: &Path, raw_abs: &Path, doc_name: &str) -> String {
    let find_block = applescript_find_doc_block(abs, raw_abs, doc_name);
    format!(
        r#"with timeout of {OSASCRIPT_TIMEOUT_SECS} seconds
    tell application "Microsoft Word"
        try
{find_block}
            if targetDoc is missing value then
                return "NO"
            else
                return "YES"
            end if
        on error errMsg number errNum
            return "ERR:" & (errNum as string) & ":" & errMsg
        end try
    end tell
end timeout"#
    )
}

pub(crate) fn parse_doc_open_probe_output(
    status_ok: bool,
    stdout: &str,
    stderr: &str,
) -> Result<bool, BridgeError> {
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
            "osascript document probe failed with non-zero exit status"
        };
        return Err(BridgeError::Automation(detail.to_string()));
    }
    if let Some(err) = stdout.strip_prefix("ERR:") {
        return Err(BridgeError::Automation(err.trim().to_string()));
    }
    match stdout {
        "YES" => Ok(true),
        "NO" => Ok(false),
        _ => Err(BridgeError::Automation(format!(
            "unexpected osascript document probe output: {stdout}"
        ))),
    }
}

#[cfg(target_os = "macos")]
fn wait_until_doc_open(
    abs: &Path,
    raw_abs: &Path,
    doc_name: &str,
    max_wait: Duration,
) -> Result<bool, BridgeError> {
    let probe = build_wait_doc_open_script(abs, raw_abs, doc_name);
    let deadline = Instant::now() + max_wait;
    let mut saw_clean_no = false;
    let mut last_err: Option<BridgeError> = None;

    loop {
        match run_osascript(&probe) {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                match parse_doc_open_probe_output(out.status.success(), &stdout, &stderr) {
                    Ok(true) => return Ok(true),
                    Ok(false) => {
                        saw_clean_no = true;
                    }
                    Err(BridgeError::Automation(msg)) if is_tcc_permission_error(&msg) => {
                        return Err(BridgeError::Automation(msg));
                    }
                    Err(err) => {
                        last_err = Some(err);
                    }
                }
            }
            Err(err) => {
                if is_tcc_permission_error(&err.to_string()) {
                    return Err(err);
                }
                last_err = Some(err);
            }
        }

        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(DOC_OPEN_POLL_INTERVAL_MS));
    }

    if saw_clean_no {
        Ok(false)
    } else if let Some(err) = last_err {
        Err(err)
    } else {
        Ok(false)
    }
}

#[cfg(target_os = "macos")]
fn wait_for_lock_file_clear(doc_path: &Path, max_wait: Duration) {
    let locks = macos_lock_file_paths(doc_path);
    if locks.is_empty() {
        return;
    }
    let deadline = Instant::now() + max_wait;
    while locks.iter().any(|lock| lock.exists()) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(target_os = "macos")]
fn open_and_wait_for_doc(abs: &Path, raw_abs: &Path, doc_name: &str) -> Result<bool, BridgeError> {
    wait_for_lock_file_clear(abs, LOCK_FILE_SETTLE_WAIT);
    launch_services_open(abs)?;
    if wait_until_doc_open(abs, raw_abs, doc_name, DOC_OPEN_INITIAL_WAIT)? {
        return Ok(true);
    }
    launch_services_open(abs)?;
    wait_until_doc_open(abs, raw_abs, doc_name, DOC_OPEN_RETRY_WAIT)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExportCandidateAttempt {
    pub(crate) close_on_success: bool,
    pub(crate) close_on_error: bool,
}

pub(crate) fn export_candidate_attempt_flags(
    was_already_open: bool,
    is_last: bool,
) -> ExportCandidateAttempt {
    ExportCandidateAttempt {
        close_on_success: !was_already_open && is_last,
        close_on_error: !was_already_open && is_last,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExportPdfLoopOutcome {
    pub(crate) succeeded_pdf: Option<PathBuf>,
    pub(crate) last_error: Option<String>,
    pub(crate) needs_close: bool,
}

pub(crate) fn run_export_pdf_candidates<F>(
    candidates: &[PathBuf],
    was_already_open: bool,
    mut attempt_fn: F,
) -> ExportPdfLoopOutcome
where
    F: FnMut(&Path, ExportCandidateAttempt) -> Result<bool, (String, bool)>,
{
    let mut needs_close = !was_already_open && !candidates.is_empty();
    let mut last_error: Option<String> = None;
    let candidate_count = candidates.len();

    for (idx, tmp_pdf) in candidates.iter().enumerate() {
        let is_last = idx + 1 == candidate_count;
        let flags = export_candidate_attempt_flags(was_already_open, is_last);
        match attempt_fn(tmp_pdf, flags) {
            Ok(true) => {
                if flags.close_on_success {
                    needs_close = false;
                }
                return ExportPdfLoopOutcome {
                    succeeded_pdf: Some(tmp_pdf.clone()),
                    last_error: None,
                    needs_close,
                };
            }
            Ok(false) => {
                if flags.close_on_success {
                    needs_close = false;
                }
                last_error = Some("Microsoft Word produced an empty PDF file".to_string());
            }
            Err((msg, script_closed_doc)) => {
                if flags.close_on_error && script_closed_doc {
                    needs_close = false;
                }
                let kind = classify_export_pdf_error(&msg);
                last_error = Some(msg);
                if matches!(
                    kind,
                    ExportPdfFailureKind::PermissionDenied
                        | ExportPdfFailureKind::DocumentLookupTimeout
                ) {
                    break;
                }
            }
        }
    }

    ExportPdfLoopOutcome {
        succeeded_pdf: None,
        last_error,
        needs_close,
    }
}

pub(crate) fn build_close_doc_script(abs: &Path, raw_abs: &Path, doc_name: &str) -> String {
    let find_block = applescript_find_doc_block(abs, raw_abs, doc_name);
    format!(
        r#"with timeout of {OSASCRIPT_TIMEOUT_SECS} seconds
    tell application "Microsoft Word"
        try
{find_block}
            if targetDoc is missing value then
                return "NOT_OPEN"
            end if
            close targetDoc saving no
            return "CLOSED"
        on error errMsg number errNum
            return "ERR:" & (errNum as string) & ":" & errMsg
        end try
    end tell
end timeout"#
    )
}

#[cfg(target_os = "macos")]
struct OpenedDocGuard {
    active: bool,
    target_abs: PathBuf,
    target_raw: PathBuf,
    target_name: String,
}

#[cfg(target_os = "macos")]
impl OpenedDocGuard {
    fn new(active: bool, target_abs: &Path, target_raw: &Path, target_name: &str) -> Self {
        Self {
            active,
            target_abs: target_abs.to_path_buf(),
            target_raw: target_raw.to_path_buf(),
            target_name: target_name.to_string(),
        }
    }

    fn arm(&mut self) {
        self.active = true;
    }

    fn disarm(&mut self) {
        self.active = false;
    }

    fn close_now(&mut self) {
        if self.active {
            self.active = false;
            if MacOsWordBridge.is_live() {
                let script =
                    build_close_doc_script(&self.target_abs, &self.target_raw, &self.target_name);
                let _ = run_osascript_with_timeout(&script, Duration::from_secs(5));
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn open_doc_with_guard(
    abs: &Path,
    raw_abs: &Path,
    doc_name: &str,
    guard: &mut OpenedDocGuard,
) -> Result<(), BridgeError> {
    match open_and_wait_for_doc(abs, raw_abs, doc_name) {
        Ok(true) => {
            guard.arm();
            Ok(())
        }
        Ok(false) => {
            guard.arm();
            Err(BridgeError::Automation(format!(
                "document '{doc_name}' could not be located in Microsoft Word after waiting for open"
            )))
        }
        Err(e) => {
            if !is_tcc_permission_error(&e.to_string()) {
                guard.arm();
            }
            Err(e)
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for OpenedDocGuard {
    fn drop(&mut self) {
        self.close_now();
    }
}

pub(crate) fn build_export_pdf_script_with_options(
    target_abs: &Path,
    target_raw: &Path,
    target_name: &str,
    tmp_pdf: &Path,
    close_on_success: bool,
    close_on_error: bool,
) -> String {
    let find_block = applescript_find_doc_block(target_abs, target_raw, target_name);
    let tmp_pdf_expr = applescript_string_expr(&tmp_pdf.display().to_string());
    let keep_open_flag = if close_on_success { "false" } else { "true" };
    let close_on_err_flag = if close_on_error { "true" } else { "false" };
    format!(
        r#"with timeout of {OSASCRIPT_TIMEOUT_SECS} seconds
    tell application "Microsoft Word"
        set targetDoc to missing value
        try
            repeat with lookupAttempt from 1 to {EXPORT_PDF_LOOKUP_ATTEMPTS}
{find_block}
                if targetDoc is not missing value then
                    exit repeat
                end if
                if lookupAttempt < {EXPORT_PDF_LOOKUP_ATTEMPTS} then
                    delay {EXPORT_PDF_LOOKUP_DELAY_SECS}
                end if
            end repeat
            if targetDoc is missing value then
                return "ERR:document could not be located in Microsoft Word"
            end if
            save as targetDoc file name ((POSIX file {tmp_pdf_expr}) as text) file format format PDF
            if not {keep_open_flag} then
                close targetDoc saving no
            end if
            return "OK"
        on error errMsg number errNum
            if {close_on_err_flag} and targetDoc is not missing value then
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

#[cfg(test)]
pub(crate) fn build_export_pdf_script(
    target_abs: &Path,
    target_raw: &Path,
    target_name: &str,
    tmp_pdf: &Path,
    was_already_open: bool,
    close_on_error: bool,
) -> String {
    build_export_pdf_script_with_options(
        target_abs,
        target_raw,
        target_name,
        tmp_pdf,
        !was_already_open,
        close_on_error && !was_already_open,
    )
}

pub(crate) fn parse_export_pdf_output(
    status_ok: bool,
    stdout: &str,
    stderr: &str,
) -> Result<(), String> {
    let stdout = stdout.trim();
    let stderr = stderr.trim();
    if status_ok && stdout == "OK" {
        return Ok(());
    }
    if let Some(msg) = stdout.strip_prefix("ERR:") {
        let trimmed = msg.trim();
        return Err(if trimmed.is_empty() {
            "unknown Microsoft Word AppleScript error".to_string()
        } else {
            trimmed.to_string()
        });
    }
    if !status_ok {
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            "osascript export_pdf failed with non-zero exit status"
        };
        return Err(detail.to_string());
    }
    Err(format!("unexpected osascript export_pdf output: {stdout}"))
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
            if is_tcc_permission_error(stderr) {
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

#[cfg(target_os = "macos")]
struct LocateTarget {
    was_already_open: bool,
    target_abs: PathBuf,
    target_raw: PathBuf,
    target_name: String,
    // Declared before `_staged_guard` so Rust drops `opened_doc_guard` first,
    // closing `targetDoc` in Word before removing any staged `.docx`.
    opened_doc_guard: OpenedDocGuard,
    _staged_guard: Option<TempDirGuard>,
}

#[cfg(target_os = "macos")]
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
    let was_already_open = if bridge.is_live() {
        wait_until_doc_open(&abs, &raw_abs, &doc_name, Duration::from_millis(400))?
    } else {
        false
    };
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
                (staged_abs, staged_path, staged_name)
            }
            None => (abs, raw_abs, doc_name),
        }
    };

    // Declared after `staged_guard` so local-var LIFO drop closes `targetDoc` before unlinking.
    let mut opened_doc_guard = OpenedDocGuard::new(false, &target_abs, &target_raw, &target_name);
    if !was_already_open {
        open_doc_with_guard(
            &target_abs,
            &target_raw,
            &target_name,
            &mut opened_doc_guard,
        )?;
    }

    Ok(LocateTarget {
        was_already_open,
        target_abs,
        target_raw,
        target_name,
        opened_doc_guard,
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

fn applescript_reset_find_block(find_var: &str, needle_var: &str) -> String {
    format!(
        r#"clear formatting {find_var}
                                set match wildcards of {find_var} to false
                                set match case of {find_var} to false
                                set match whole word of {find_var} to false
                                set match sounds like of {find_var} to false
                                set match all word forms of {find_var} to false
                                try
                                    set match byte of {find_var} to false
                                end try
                                try
                                    set match fuzzy of {find_var} to false
                                end try
                                set format of {find_var} to false
                                set forward of {find_var} to true
                                set wrap of {find_var} to find stop
                                set content of {find_var} to {needle_var}"#
    )
}

fn applescript_locate_needle_block() -> String {
    let reset_my_find = applescript_reset_find_block("myFind", "qNeedle");
    let reset_sel_find = applescript_reset_find_block("selFind", "qNeedle");
    format!(
        r#"                            set locateFound to false
                            set locatePage to 0
                            set locateLine to 0
                            set locateErr to ""
                            set rStart to -1
                            set rEnd to -1
                            tell targetDoc
                                set myRange to create range start 0 end 0
                                set myFind to find object of myRange
                                {reset_my_find}
                                execute find myFind
                                if (found of myFind) is true then
                                    set locateFound to true
                                    try
                                        set rStart to (start of content of myRange) as integer
                                        set rEnd to (end of content of myRange) as integer
                                    end try
                                    if rEnd > rStart then
                                        try
                                            -- collapse range returns a new text range per Word.sdef; capture it so multi-page matches report their starting page/line.
                                            set myRange to collapse range myRange direction collapse start
                                            set pStr to (get range information myRange information type active end adjusted page number) as string
                                            set lStr to (get range information myRange information type first character line number) as string
                                            set pInt to pStr as integer
                                            set lInt to lStr as integer
                                            if pInt >= 1 and lInt >= 1 then
                                                if not (pInt is 1 and lInt is 1 and rStart > 0) then
                                                    set locatePage to pInt
                                                    set locateLine to lInt
                                                end if
                                            end if
                                        end try
                                    end if
                                end if
                            end tell
                            if locateFound is true and (locatePage < 1 or locateLine < 1) then
                                try
                                    activate object targetDoc
                                end try
                                set docWin to missing value
                                try
                                    set docWin to active window of targetDoc
                                on error
                                    try
                                        set docWin to window 1 of targetDoc
                                    end try
                                end try
                                if docWin is not missing value then
                                    try
                                        activate object docWin
                                    end try
                                    set sel to selection of docWin
                                else
                                    set sel to selection
                                end if
                                if hasOrigBounds is false then
                                    try
                                        set origSel to sel
                                        set origStart to (selection start of sel) as integer
                                        set origEnd to (selection end of sel) as integer
                                        set hasOrigBounds to true
                                    end try
                                end if
                                if rEnd > rStart then
                                    set anyMutatedSel to true
                                    set selection end of sel to rStart
                                    set selection start of sel to rStart
                                    set selection end of sel to rStart
                                    set pStr to (get selection information sel information type active end adjusted page number) as string
                                    set lStr to (get selection information sel information type first character line number) as string
                                    set pInt to 0
                                    set lInt to 0
                                    try
                                        set pInt to pStr as integer
                                        set lInt to lStr as integer
                                    end try
                                    if pInt >= 1 and lInt >= 1 then
                                        set locatePage to pInt
                                        set locateLine to lInt
                                    else
                                        set locateErr to "Word selection information returned invalid coordinates: " & pStr & "," & lStr
                                    end if
                                else
                                    set anyMutatedSel to true
                                    try
                                        set selection start of sel to 0
                                        set selection end of sel to 0
                                    on error
                                        home key sel move a story item
                                    end try
                                    set selFind to find object of sel
                                    {reset_sel_find}
                                    execute find selFind
                                    if (found of selFind) is false then
                                        set locateFound to false
                                    else if (found of selFind) is true then
                                        set hitStart to -1
                                        set hitEnd to -1
                                        try
                                            set hitStart to (selection start of sel) as integer
                                            set hitEnd to (selection end of sel) as integer
                                        end try
                                        if hitEnd > hitStart then
                                            set selection end of sel to hitStart
                                            set selection start of sel to hitStart
                                            set selection end of sel to hitStart
                                            set pStr to (get selection information sel information type active end adjusted page number) as string
                                            set lStr to (get selection information sel information type first character line number) as string
                                            set pInt to 0
                                            set lInt to 0
                                            try
                                                set pInt to pStr as integer
                                                set lInt to lStr as integer
                                            end try
                                            if pInt >= 1 and lInt >= 1 then
                                                set locatePage to pInt
                                                set locateLine to lInt
                                            else
                                                set locateErr to "Word selection information returned invalid coordinates: " & pStr & "," & lStr
                                            end if
                                        else
                                            set locateErr to "Word execute find reported match but selection remained collapsed at start " & (hitStart as string) & " end " & (hitEnd as string)
                                        end if
                                    else
                                        set locateErr to "Word execute find returned unexpected found state on selection fallback"
                                    end if
                                end if
                            end if"#
    )
}

fn applescript_restore_selection_block(was_open_flag: &str) -> String {
    format!(
        r#"if {was_open_flag} and anyMutatedSel and hasOrigBounds then
                try
                    set restoreSel to origSel
                    if restoreSel is missing value then
                        set restoreSel to selection of (active window of targetDoc)
                    end if
                    set selection end of restoreSel to origEnd
                    set selection start of restoreSel to origStart
                    set selection end of restoreSel to origEnd
                end try
            end if"#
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
    let needle_expr = applescript_string_expr(&sanitized);
    let locate_block = applescript_locate_needle_block();
    let restore_block = applescript_restore_selection_block(was_open_flag);
    format!(
        r#"with timeout of {OSASCRIPT_TIMEOUT_SECS} seconds
    tell application "Microsoft Word"
        set origSel to missing value
        set origStart to -1
        set origEnd to -1
        set hasOrigBounds to false
        set anyMutatedSel to false
        try
{find_block}
            if targetDoc is missing value then
                return "ERR:document not open in Microsoft Word"
            end if
            set qNeedle to {needle_expr}
            if qNeedle is "" then
                set outVal to "NOT_FOUND"
            else
                if {was_open_flag} then
                    try
                        set origSel to selection of (active window of targetDoc)
                        set origStart to (selection start of origSel) as integer
                        set origEnd to (selection end of origSel) as integer
                        set hasOrigBounds to true
                    end try
                end if
                try
                    repaginate targetDoc
                end try
{locate_block}
                if locateErr is not "" then
                    set outVal to "ERR:" & locateErr
                else if locateFound is false then
                    set outVal to "NOT_FOUND"
                else if locatePage >= 1 and locateLine >= 1 then
                    set outVal to (locatePage as string) & "," & (locateLine as string)
                else
                    set outVal to "ERR:Word locate produced invalid page/line coordinates"
                end if
            end if
            {restore_block}
            if not {was_open_flag} then
                close targetDoc saving no
            end if
            return outVal
        on error errMsg number errNum
            {restore_block}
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
        && let (Ok(page), Ok(line)) = (
            parts[0].trim().parse::<i32>(),
            parts[1].trim().parse::<i32>(),
        )
    {
        if page >= 1 && line >= 1 {
            return Ok(Some(PageLine { page, line }));
        }
        return Err(BridgeError::Automation(format!(
            "Word locate returned non-positive page/line coordinates: {stdout}"
        )));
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
        .map(|p| applescript_string_expr(&sanitize_locate_query(p)))
        .collect();
    let retry_items: Vec<String> = phrases
        .iter()
        .map(|p| applescript_string_expr(&shorten_for_1708_retry(&sanitize_locate_query(p))))
        .collect();
    let queries_lit = query_items.join(", ");
    let retries_lit = retry_items.join(", ");
    let locate_block = applescript_locate_needle_block();
    let restore_block = applescript_restore_selection_block(was_open_flag);

    format!(
        r#"with timeout of {timeout_secs} seconds
    tell application "Microsoft Word"
        set origSel to missing value
        set origStart to -1
        set origEnd to -1
        set hasOrigBounds to false
        set anyMutatedSel to false
        try
{find_block}
            if targetDoc is missing value then
                return "ERR:document not open in Microsoft Word"
            end if
            if {was_open_flag} then
                try
                    set origSel to selection of (active window of targetDoc)
                    set origStart to (selection start of origSel) as integer
                    set origEnd to (selection end of origSel) as integer
                    set hasOrigBounds to true
                end try
            end if
            try
                repaginate targetDoc
            end try
            set queryList to {{{queries_lit}}}
            set retryList to {{{retries_lit}}}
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
{locate_block}
                            if locateErr is not "" then
                                set lineOut to (qIdx as string) & ":ERR:" & locateErr
                            else if locateFound is false then
                                set lineOut to (qIdx as string) & ":NOT_FOUND"
                            else if locatePage >= 1 and locateLine >= 1 then
                                set lineOut to (qIdx as string) & ":FOUND:" & (locatePage as string) & "," & (locateLine as string)
                            else
                                set lineOut to (qIdx as string) & ":ERR:Word locate produced invalid page/line coordinates"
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
            {restore_block}
            if not {was_open_flag} then
                close targetDoc saving no
            end if
            return outLines
        on error errMsg number errNum
            {restore_block}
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
                && let (Ok(page), Ok(line_num)) = (
                    parts[0].trim().parse::<i32>(),
                    parts[1].trim().parse::<i32>(),
                )
            {
                if page >= 1 && line_num >= 1 {
                    out[idx] = Some(PageLine {
                        page,
                        line: line_num,
                    });
                    seen[idx] = true;
                } else {
                    return Err(BridgeError::Automation(format!(
                        "Word locate_phrases returned non-positive page/line coordinates: {line}"
                    )));
                }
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

pub(crate) fn build_sync_fields_script(
    abs: &Path,
    raw_abs: &Path,
    doc_name: &str,
    was_already_open: bool,
) -> String {
    let find_block = applescript_find_doc_block(abs, raw_abs, doc_name);
    let was_open_flag = if was_already_open { "true" } else { "false" };
    format!(
        r#"with timeout of {OSASCRIPT_TIMEOUT_SECS} seconds
    tell application "Microsoft Word"
        set targetDoc to missing value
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
        on error errMsg number errNum
            if not {was_open_flag} and targetDoc is not missing value then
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

pub(crate) fn parse_sync_fields_output(
    status_ok: bool,
    stdout: &str,
    stderr: &str,
    was_already_open: bool,
) -> Result<FieldSyncBridgeReport, BridgeError> {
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
            "osascript sync_fields failed with non-zero exit status"
        };
        return Err(BridgeError::Automation(detail.to_string()));
    }
    if let Some(err) = stdout.strip_prefix("ERR:") {
        return Err(BridgeError::Automation(err.trim().to_string()));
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
                vec!["Updated fields and saved already-open Microsoft Word document".to_string()]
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

#[cfg(target_os = "macos")]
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
            wait_for_lock_file_clear(doc_path, Duration::from_secs(3));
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
        let mut target = prepare_locate_target(self, doc_path)?;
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
        let first_res = parse_locate_phrase_output(out.status.success(), &stdout, &stderr);
        if first_res.is_ok() || (out.status.success() && stdout.trim().starts_with("ERR:")) {
            target.opened_doc_guard.disarm();
        }
        match first_res {
            Err(BridgeError::Automation(ref err)) if is_apple_event_1708_error(err) => {
                let retry_phrase = shorten_for_1708_retry(&sanitized);
                thread::sleep(Duration::from_millis(150));
                if !target.was_already_open {
                    open_doc_with_guard(
                        &target.target_abs,
                        &target.target_raw,
                        &target.target_name,
                        &mut target.opened_doc_guard,
                    )?;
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
                let retry_res = parse_locate_phrase_output(
                    retry_out.status.success(),
                    &retry_stdout,
                    &retry_stderr,
                );
                if retry_res.is_ok()
                    || (retry_out.status.success() && retry_stdout.trim().starts_with("ERR:"))
                {
                    target.opened_doc_guard.disarm();
                }
                match retry_res {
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
        let mut target = prepare_locate_target(self, doc_path)?;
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
        let res = parse_locate_phrases_output(out.status.success(), &stdout, &stderr, phrases);
        if res.is_ok() || (out.status.success() && stdout.trim().starts_with("ERR:")) {
            target.opened_doc_guard.disarm();
        }
        res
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
                let was_already_open = if self.is_live() {
                    match wait_until_doc_open(
                        &abs_doc,
                        &raw_abs,
                        doc_name,
                        Duration::from_millis(300),
                    ) {
                        Ok(open) => open,
                        Err(e) => {
                            word_err = Some(e.to_string());
                            false
                        }
                    }
                } else {
                    false
                };
                let mut _staged_guard: Option<TempDirGuard> = None;
                let (target_abs, target_raw, target_name) = if word_err.is_some()
                    || was_already_open
                {
                    (abs_doc.clone(), raw_abs.clone(), doc_name.to_string())
                } else {
                    let (open_abs, open_raw, open_name) =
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
                                (staged_abs, staged_path, staged_name)
                            }
                            Ok(None) => (abs_doc.clone(), raw_abs.clone(), doc_name.to_string()),
                            Err(e) => {
                                word_err = Some(e.to_string());
                                (abs_doc.clone(), raw_abs.clone(), doc_name.to_string())
                            }
                        };
                    (open_abs, open_raw, open_name)
                };

                // Declare `opened_doc_guard` after `_staged_guard` so Rust drops it first,
                // closing `targetDoc` in Microsoft Word before removing any staged `.docx`.
                let mut opened_doc_guard =
                    OpenedDocGuard::new(false, &target_abs, &target_raw, &target_name);
                if word_err.is_none()
                    && !was_already_open
                    && let Err(e) = open_doc_with_guard(
                        &target_abs,
                        &target_raw,
                        &target_name,
                        &mut opened_doc_guard,
                    )
                {
                    word_err = Some(e.to_string());
                }

                if word_err.is_none() {
                    let candidates = build_pdf_temp_candidates(&abs_doc, out_pdf);
                    let outcome = run_export_pdf_candidates(
                        &candidates,
                        was_already_open,
                        |tmp_pdf, flags| {
                            let _tmp_guard = TempFileGuard(tmp_pdf.to_path_buf());
                            let script = build_export_pdf_script_with_options(
                                &target_abs,
                                &target_raw,
                                &target_name,
                                tmp_pdf,
                                flags.close_on_success,
                                flags.close_on_error,
                            );
                            match run_osascript(&script) {
                                Ok(out) => {
                                    let stdout = String::from_utf8_lossy(&out.stdout);
                                    let stderr = String::from_utf8_lossy(&out.stderr);
                                    match parse_export_pdf_output(
                                        out.status.success(),
                                        &stdout,
                                        &stderr,
                                    ) {
                                        Ok(()) => {
                                            let non_empty =
                                                fs::metadata(tmp_pdf).is_ok_and(|m| m.len() > 0);
                                            if non_empty {
                                                move_file_cross_fs(tmp_pdf, out_pdf)
                                                    .map_err(|e| (e.to_string(), false))?;
                                                Ok(true)
                                            } else {
                                                Ok(false)
                                            }
                                        }
                                        Err(msg) => {
                                            let script_closed = out.status.success()
                                                && stdout.trim().starts_with("ERR:");
                                            Err((msg, script_closed))
                                        }
                                    }
                                }
                                Err(e) => Err((e.to_string(), false)),
                            }
                        },
                    );
                    if !outcome.needs_close {
                        opened_doc_guard.disarm();
                    } else {
                        opened_doc_guard.close_now();
                    }
                    if outcome.succeeded_pdf.is_some() {
                        return Ok(());
                    }
                    word_err = outcome.last_error;
                } else {
                    opened_doc_guard.close_now();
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
                Err(BridgeError::Automation(format_export_pdf_fallback_error(
                    &word_err.unwrap_or_default(),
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

        let was_already_open = if self.is_live() {
            wait_until_doc_open(&abs, &raw_abs, doc_name, Duration::from_millis(300))?
        } else {
            false
        };
        let mut opened_doc_guard = OpenedDocGuard::new(false, &abs, &raw_abs, doc_name);
        if !was_already_open {
            open_doc_with_guard(&abs, &raw_abs, doc_name, &mut opened_doc_guard)?;
        }

        let script = build_sync_fields_script(&abs, &raw_abs, doc_name, was_already_open);
        let out = run_osascript(&script)?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let res =
            parse_sync_fields_output(out.status.success(), &stdout, &stderr, was_already_open);
        if res.is_ok() || (out.status.success() && stdout.trim().starts_with("ERR:")) {
            opened_doc_guard.disarm();
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Read};

    use zip::{CompressionMethod, ZipArchive};

    use crate::dirty::{
        assert_skips_staging_for_clean_docx, strip_dirty_fields_xml, strip_update_fields_xml,
        write_test_docx,
    };

    #[test]
    fn escapes_applescript_and_resolves_word_lock_file() {
        assert_eq!(escape_applescript(r#"a"b\c"#), r#"a\"b\\c"#);
        assert_eq!(
            escape_applescript("line1\r\nline2\tcol\0"),
            r"line1\r\nline2\tcol"
        );
        let lock = lock_file_path(Path::new("/tmp/manuscript.docx")).unwrap();
        assert_eq!(lock, Path::new("/tmp/~$nuscript.docx"));
        assert_eq!(
            lock_file_path(Path::new("/tmp/paper.docx")).unwrap(),
            Path::new("/tmp/~$paper.docx")
        );
        assert_eq!(
            lock_file_path(Path::new("/tmp/abcdefg.docx")).unwrap(),
            Path::new("/tmp/~$bcdefg.docx")
        );
        assert_eq!(
            lock_file_path(Path::new("/tmp/气候变化影响研究.docx")).unwrap(),
            Path::new("/tmp/~$变化影响研究.docx")
        );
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

    #[cfg(unix)]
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
        let dir_a = std::env::temp_dir().join("wordx-pdf-cand-a");
        let dir_b = std::env::temp_dir().join("wordx-pdf-cand-b");
        let doc = dir_a.join("manuscript.docx");
        let out = dir_b.join("out.pdf");
        let cands = build_pdf_temp_candidates(&doc, &out);
        assert!(cands.iter().any(|p| p.parent() == Some(dir_b.as_path())));
        assert!(cands.iter().any(|p| p.parent() == Some(dir_a.as_path())));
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
        let _src_guard = TempDirGuard::create_unique("wordx-macos-stage-src").unwrap();
        let src_docx = _src_guard.path().join("manuscript.docx");

        let doc_xml = br#"<?xml version="1.0" encoding="UTF-8"?><w:document><w:body><w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r></w:p></w:body></w:document>"#;
        let settings_xml =
            br#"<w:settings><w:zoom w:percent="100"/><w:updateFields w:val="1"/></w:settings>"#;
        let styles_xml =
            br#"<w:styles><w:style w:type="paragraph" w:styleId="Normal"/></w:styles>"#;
        let media_bytes = b"\x89PNG\r\n\x1a\nFAKEPNGPAYLOAD";

        write_test_docx(
            &src_docx,
            &[
                ("word/document.xml", CompressionMethod::Deflated, doc_xml),
                (
                    "word/settings.xml",
                    CompressionMethod::Deflated,
                    settings_xml,
                ),
                ("word/styles.xml", CompressionMethod::Deflated, styles_xml),
                (
                    "word/media/image1.png",
                    CompressionMethod::Stored,
                    media_bytes,
                ),
            ],
        );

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
        assert_skips_staging_for_clean_docx("wordx-macos-stage-clean");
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
    fn applescript_string_expr_encodes_cjk_and_astral_via_utxt_and_keeps_ascii_quoted() {
        assert_eq!(applescript_string_expr("plain ascii"), "\"plain ascii\"");
        assert_eq!(applescript_string_expr(r#"a"b\c"#), r#""a\"b\\c""#);

        let cjk = "气候变化";
        assert_eq!(
            applescript_string_expr(cjk),
            "(«data utxt6C14501953D85316» as Unicode text)"
        );

        let mixed = "Fig. 1 气候变化，温度上升。";
        let mixed_expr = applescript_string_expr(mixed);
        assert!(mixed_expr.starts_with("(«data utxt"));
        assert!(mixed_expr.ends_with("» as Unicode text)"));
        assert!(!mixed_expr.contains("气候"));

        // Astral emoji encodes cleanly as UTF-16 surrogate pair D83C DF0A.
        assert_eq!(
            applescript_string_expr("🌊"),
            "(«data utxtD83CDF0A» as Unicode text)"
        );
    }

    #[test]
    fn locate_phrase_script_uses_range_find_with_selection_fallback_and_caps_255_chars() {
        let p = Path::new("/tmp/manuscript.docx");
        let script =
            build_locate_phrase_script(p, p, "manuscript.docx", "alpha\r\nbeta\tgamma", true);

        assert!(script.contains("create range start 0 end 0"));
        assert!(script.contains("find object of myRange"));
        assert!(script.contains("get range information myRange"));
        assert!(script.contains("start of content of myRange"));
        assert!(script.contains("end of content of myRange"));
        assert!(script.contains("repaginate targetDoc"));
        assert!(script.contains("clear formatting myFind"));
        assert!(script.contains("set match wildcards of myFind to false"));
        assert!(script.contains("set match byte of myFind to false"));
        assert!(script.contains("set match fuzzy of myFind to false"));
        assert!(script.contains("set forward of myFind to true"));
        assert!(script.contains("set wrap of myFind to find stop"));
        assert!(script.contains("(found of myFind) is true"));
        assert!(!script.contains("set found to execute find"));
        assert!(!script.contains("select myRange"));
        assert!(script.contains("active end adjusted page number"));
        assert!(script.contains("first character line number"));
        assert!(script.contains(r#"set qNeedle to "alpha beta gamma""#));
        assert!(script.contains("set content of myFind to qNeedle"));
        // Guards against stale (1, 1) on range offsets > 0 and stuck-at-0 selection fallback.
        assert!(script.contains("not (pInt is 1 and lInt is 1 and rStart > 0)"));
        assert!(script.contains("find object of sel"));
        assert!(script.contains("selection start of sel"));
        assert!(script.contains("selection end of sel"));
        assert!(script.contains("set myRange to collapse range myRange direction collapse start"));
        assert!(script.contains("set selection end of sel to rStart"));
        assert!(script.contains("set selection start of sel to rStart"));
        assert!(script.contains("set selection end of sel to hitStart"));
        assert!(script.contains("set selection start of sel to hitStart"));
        let collapse_idx = script
            .find("set myRange to collapse range myRange direction collapse start")
            .unwrap();
        let range_info_idx = script.find("get range information myRange").unwrap();
        assert!(collapse_idx < range_info_idx);
        let rstart_sel_idx = script.find("set selection start of sel to rStart").unwrap();
        let hitstart_sel_idx = script
            .find("set selection start of sel to hitStart")
            .unwrap();
        let sel_info_after_rstart = script[rstart_sel_idx..]
            .find("get selection information sel")
            .unwrap();
        let sel_info_after_hitstart = script[hitstart_sel_idx..]
            .find("get selection information sel")
            .unwrap();
        assert!(sel_info_after_rstart > 0);
        assert!(sel_info_after_hitstart > 0);
        assert!(script.contains("if hitEnd > hitStart then"));
        assert!(script.contains("selection remained collapsed at start"));

        // Verify >255-char CJK (encoded as UTF-16 utxt hex: 200 * 4 = 800 hex digits) and ASCII truncation.
        let cjk_long = "全球变暖导致环流减弱".repeat(30); // 300 CJK chars
        let cjk_script = build_locate_phrase_script(p, p, "manuscript.docx", &cjk_long, false);
        let cjk_marker = "set qNeedle to («data utxt";
        let cjk_start = cjk_script.find(cjk_marker).unwrap() + cjk_marker.len();
        let cjk_end = cjk_start + cjk_script[cjk_start..].find("» as Unicode text)").unwrap();
        let cjk_hex = &cjk_script[cjk_start..cjk_end];
        assert_eq!(cjk_hex.len(), 200 * 4);

        let ascii_long = "circulation ".repeat(30); // 360 chars
        let ascii_script = build_locate_phrase_script(p, p, "manuscript.docx", &ascii_long, false);
        let ascii_marker = "set qNeedle to \"";
        let ascii_start = ascii_script.find(ascii_marker).unwrap() + ascii_marker.len();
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
        assert_eq!(
            parse_locate_phrase_output(true, "1,1\n", "").unwrap(),
            Some(PageLine { page: 1, line: 1 })
        );
        // Empty stdout or non-positive coordinates must never silently resolve to Page 1, Line 1.
        assert!(matches!(
            parse_locate_phrase_output(true, "", ""),
            Err(BridgeError::Automation(_))
        ));
        assert!(matches!(
            parse_locate_phrase_output(true, "0,1\n", ""),
            Err(BridgeError::Automation(_))
        ));
        assert!(matches!(
            parse_locate_phrase_output(true, "1,0\n", ""),
            Err(BridgeError::Automation(_))
        ));
        assert!(matches!(
            parse_locate_phrase_output(true, "-1,1\n", ""),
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
    fn locate_phrases_batch_script_and_parser_handle_cjk_and_multi_queries() {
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
        assert!(script.contains("repaginate targetDoc"));
        assert!(script.contains("clear formatting myFind"));
        assert!(script.contains("set match wildcards of myFind to false"));
        assert!(script.contains("(found of myFind) is true"));
        assert!(script.contains("set myRange to collapse range myRange direction collapse start"));
        assert!(script.contains("set selection start of sel to rStart"));
        assert!(script.contains("set selection start of sel to hitStart"));
        assert!(script.contains("repeat with qIdx from 1 to (count of queryList)"));
        assert!(script.contains("if hitEnd > hitStart then"));

        let cjk_queries = [
            "第十段：气候变化对全球大气环流产生深远影响。",
            "第十一段：热带对流层温度梯度变化显著。",
            "不存在的段落文本",
        ];
        let cjk_script = build_locate_phrases_script(p, p, "manuscript.docx", &cjk_queries, true);
        for q in &cjk_queries {
            assert!(
                cjk_script.contains(&applescript_string_expr(q)),
                "missing utxt encoding for query {q}"
            );
        }
        assert!(!cjk_script.contains("第十段"));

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

        let invalid_coords = parse_locate_phrases_output(
            true,
            "1:FOUND:0,1\n2:NOT_FOUND\n",
            "",
            &["first", "second"],
        )
        .unwrap_err();
        assert!(matches!(invalid_coords, BridgeError::Automation(_)));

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

    #[test]
    fn applescript_doc_matcher_resolves_posix_files_trailing_separators_and_cjk() {
        let cjk_doc = Path::new("/tmp/目录/气候论文.docx");
        let block = applescript_find_doc_block(
            Path::new("/private/tmp/目录/气候论文.docx"),
            cjk_doc,
            "气候论文.docx",
        );
        assert!(block.contains("POSIX path of ((POSIX file fnText) as alias)"));
        assert!(block.contains("POSIX path of (fnText as alias)"));
        assert!(block.contains("if dPath ends with \"/\" then"));
        assert!(block.contains("if dPath ends with \":\" then"));
        assert!(block.contains("POSIX path of ((POSIX file joinedPosix) as alias)"));
        assert!(block.contains(&applescript_string_expr("/private/tmp/目录/气候论文.docx")));
        assert!(block.contains(&applescript_string_expr("气候论文.docx")));
    }

    #[test]
    fn wait_doc_open_script_and_probe_parser_surface_tcc_errors_instead_of_swallowing() {
        let p = Path::new("/tmp/sample.docx");
        let script = build_wait_doc_open_script(p, p, "sample.docx");
        assert!(script.contains("on error errMsg number errNum"));
        assert!(script.contains(r#"return "ERR:" & (errNum as string) & ":" & errMsg"#));
        assert!(script.contains("return \"YES\""));
        assert!(script.contains("return \"NO\""));

        assert!(parse_doc_open_probe_output(true, "YES\n", "").unwrap());
        assert!(!parse_doc_open_probe_output(true, "  NO\r\n", "").unwrap());

        let tcc_stderr = parse_doc_open_probe_output(
            false,
            "",
            "execution error: Not authorized to send Apple events to Microsoft Word. (-1743)",
        )
        .unwrap_err();
        assert!(matches!(
            tcc_stderr,
            BridgeError::Automation(ref m) if is_tcc_permission_error(m) && m.contains("-1743")
        ));

        let tcc_stdout = parse_doc_open_probe_output(
            true,
            "ERR:-1743:Not authorized to send Apple events to Microsoft Word.",
            "",
        )
        .unwrap_err();
        assert!(matches!(
            tcc_stdout,
            BridgeError::Automation(ref m) if is_tcc_permission_error(m)
        ));

        let empty_out = parse_doc_open_probe_output(true, "", "").unwrap_err();
        assert!(matches!(
            empty_out,
            BridgeError::Automation(ref m) if m.contains("unexpected osascript document probe output")
        ));
    }

    #[test]
    fn export_pdf_script_polls_document_lookup_and_preserves_doc_across_intermediate_candidates() {
        let doc = Path::new("/private/tmp/sample.docx");
        let raw_doc = Path::new("/tmp/sample.docx");
        let tmp_pdf = Path::new("/tmp/wordx-tmp-1.pdf");

        let intermediate =
            build_export_pdf_script(doc, raw_doc, "sample.docx", tmp_pdf, false, false);
        assert!(intermediate.contains("repeat with lookupAttempt from 1 to 6"));
        assert!(intermediate.contains("delay 0.2"));
        assert!(intermediate.contains("if targetDoc is not missing value then"));
        assert!(intermediate.contains("exit repeat"));
        assert!(intermediate.contains("full name of d"));
        assert!(intermediate.contains("POSIX path of ((POSIX file fnText) as alias)"));
        assert!(intermediate.contains("on error errMsg number errNum"));
        assert!(intermediate.contains(r#"return "ERR:" & (errNum as string) & ":" & errMsg"#));
        assert!(
            intermediate.contains("if not false then\n                close targetDoc saving no")
        );
        assert!(intermediate.contains("if false and targetDoc is not missing value then"));

        let final_cand = build_export_pdf_script(doc, raw_doc, "sample.docx", tmp_pdf, false, true);
        assert!(final_cand.contains("if true and targetDoc is not missing value then"));

        let already_open_cand =
            build_export_pdf_script(doc, raw_doc, "sample.docx", tmp_pdf, true, true);
        assert!(already_open_cand.contains("if not true then"));
        assert!(already_open_cand.contains("if false and targetDoc is not missing value then"));

        let cjk_script = build_export_pdf_script(
            Path::new("/tmp/研究/气候.docx"),
            Path::new("/tmp/研究/气候.docx"),
            "气候.docx",
            Path::new("/tmp/研究/导出.pdf"),
            false,
            true,
        );
        assert!(cjk_script.contains(&applescript_string_expr("/tmp/研究/导出.pdf")));
        assert!(cjk_script.contains(&applescript_string_expr("气候.docx")));
        assert!(!cjk_script.contains("导出.pdf"));
    }

    #[test]
    fn export_pdf_output_parser_and_error_classifier_distinguish_lookup_races_from_tcc() {
        assert!(parse_export_pdf_output(true, "OK\n", "").is_ok());

        let lookup_err = parse_export_pdf_output(
            true,
            "ERR:document could not be located in Microsoft Word\n",
            "",
        )
        .unwrap_err();
        assert_eq!(
            classify_export_pdf_error(&lookup_err),
            ExportPdfFailureKind::DocumentLookupTimeout
        );
        let lookup_msg = format_export_pdf_fallback_error(&lookup_err);
        assert!(lookup_msg.contains("lookup timeout"));
        assert!(lookup_msg.contains("Automation permissions appear intact"));
        assert!(!lookup_msg.contains("Grant Automation/Files permission"));

        let wait_timeout_msg = format_export_pdf_fallback_error(
            "document 'sample.docx' could not be located in Microsoft Word after waiting for open",
        );
        assert!(wait_timeout_msg.contains("lookup timeout"));
        assert!(!wait_timeout_msg.contains("Grant Automation/Files permission"));

        let tcc_err = parse_export_pdf_output(
            false,
            "",
            "execution error: Not authorized to send Apple events to Microsoft Word. (-1743)",
        )
        .unwrap_err();
        assert_eq!(
            classify_export_pdf_error(&tcc_err),
            ExportPdfFailureKind::PermissionDenied
        );
        let tcc_msg = format_export_pdf_fallback_error(&tcc_err);
        assert!(tcc_msg.contains("Grant Automation/Files permission for Microsoft Word"));

        assert_eq!(
            classify_export_pdf_error("-1744:User authorization required"),
            ExportPdfFailureKind::PermissionDenied
        );
        assert_eq!(
            classify_export_pdf_error("-10004:A privilege violation occurred."),
            ExportPdfFailureKind::PermissionDenied
        );
        assert_eq!(
            classify_export_pdf_error("未授权向“Microsoft Word”发送 Apple 事件。"),
            ExportPdfFailureKind::PermissionDenied
        );

        let empty_pdf_err = "Microsoft Word produced an empty PDF file";
        assert_eq!(
            classify_export_pdf_error(empty_pdf_err),
            ExportPdfFailureKind::Other
        );
        let other_msg = format_export_pdf_fallback_error(empty_pdf_err);
        assert!(other_msg.contains("without modal dialogs"));
        assert!(!other_msg.contains("Grant Automation/Files permission"));

        let unexpected = parse_export_pdf_output(true, "", "").unwrap_err();
        assert!(unexpected.contains("unexpected osascript export_pdf output"));
    }

    #[test]
    fn export_pdf_candidate_loop_preserves_doc_across_empty_c0_and_closes_on_early_exit() {
        let doc = Path::new("/private/tmp/sample.docx");
        let raw_doc = Path::new("/tmp/sample.docx");
        let candidates = vec![
            PathBuf::from("/tmp/c0.pdf"),
            PathBuf::from("/tmp/c1.pdf"),
            PathBuf::from("/tmp/c2.pdf"),
        ];

        // Candidate 0 writes an empty PDF, so intermediate script must NOT close targetDoc;
        // Candidate 1 succeeds without closing targetDoc either, so caller must close it.
        let mut seen_flags = Vec::new();
        let outcome = run_export_pdf_candidates(&candidates, false, |path, flags| {
            seen_flags.push((path.to_path_buf(), flags));
            if path == Path::new("/tmp/c0.pdf") {
                Ok(false)
            } else {
                Ok(true)
            }
        });
        assert_eq!(outcome.succeeded_pdf, Some(PathBuf::from("/tmp/c1.pdf")));
        assert!(outcome.needs_close);
        assert!(!seen_flags[0].1.close_on_success);
        assert!(!seen_flags[0].1.close_on_error);
        assert!(!seen_flags[1].1.close_on_success);
        assert!(!seen_flags[1].1.close_on_error);

        let intermediate_script = build_export_pdf_script_with_options(
            doc,
            raw_doc,
            "sample.docx",
            &candidates[0],
            seen_flags[0].1.close_on_success,
            seen_flags[0].1.close_on_error,
        );
        assert!(
            intermediate_script
                .contains("if not true then\n                close targetDoc saving no")
        );

        // Early break on PermissionDenied / DocumentLookupTimeout on candidate 0 must still require closing.
        let perm_outcome = run_export_pdf_candidates(&candidates, false, |_, _| {
            Err(("-1743:Not authorized".to_string(), true))
        });
        assert!(perm_outcome.succeeded_pdf.is_none());
        assert!(perm_outcome.needs_close);

        let lookup_outcome = run_export_pdf_candidates(&candidates, false, |_, _| {
            Err((
                "document could not be located in Microsoft Word".to_string(),
                true,
            ))
        });
        assert!(lookup_outcome.succeeded_pdf.is_none());
        assert!(lookup_outcome.needs_close);

        // When the last candidate closes targetDoc inside AppleScript, needs_close becomes false.
        let last_ok = run_export_pdf_candidates(&candidates, false, |path, flags| {
            if path == Path::new("/tmp/c2.pdf") {
                assert!(flags.close_on_success);
                assert!(flags.close_on_error);
                Ok(true)
            } else {
                Ok(false)
            }
        });
        assert_eq!(last_ok.succeeded_pdf, Some(PathBuf::from("/tmp/c2.pdf")));
        assert!(!last_ok.needs_close);

        // When document was already open in Word, bridge never closes it.
        let already_open_outcome = run_export_pdf_candidates(&candidates, true, |_, flags| {
            assert!(!flags.close_on_success);
            assert!(!flags.close_on_error);
            Err(("-1743:Not authorized".to_string(), false))
        });
        assert!(!already_open_outcome.needs_close);

        let close_script = build_close_doc_script(doc, raw_doc, "sample.docx");
        assert!(close_script.contains("close targetDoc saving no"));
        assert!(close_script.contains("return \"NOT_OPEN\""));
    }

    #[test]
    fn sync_fields_script_closes_newly_opened_doc_on_error_and_parses_reports() {
        let doc = Path::new("/tmp/manuscript.docx");
        let fresh_script = build_sync_fields_script(doc, doc, "manuscript.docx", false);
        assert!(fresh_script.contains("set targetDoc to missing value"));
        assert!(fresh_script.contains("on error errMsg number errNum"));
        assert!(fresh_script.contains(
            "if not false and targetDoc is not missing value then\n                try\n                    close targetDoc saving no\n                end try\n            end if"
        ));

        let open_script = build_sync_fields_script(doc, doc, "manuscript.docx", true);
        assert!(open_script.contains("if not true and targetDoc is not missing value then"));

        let report = parse_sync_fields_output(true, "3,12\n", "", false).unwrap();
        assert_eq!(report.stories_updated, 3);
        assert_eq!(report.fields_updated, 12);
        assert_eq!(report.updated_via, "macos_word_applescript");

        let err = parse_sync_fields_output(true, "ERR:-1708:failed", "", false).unwrap_err();
        assert!(matches!(err, BridgeError::Automation(ref m) if m.contains("-1708")));
    }
}
