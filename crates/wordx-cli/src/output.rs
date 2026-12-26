use std::any::Any;
use std::borrow::Cow;
use std::io::{self, Write};
use std::panic::UnwindSafe;
use std::path::Path;
use std::process::ExitCode;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wordx_pkg::{SaveReport, sha256_file_hex};

pub const EXIT_PANIC: u8 = 101;

/// Returns `true` for ASCII C0/C1/DEL control chars, Unicode Bidi controls,
/// line/paragraph separators, and Unicode tag characters that can spoof terminal output.
pub fn is_unsafe_terminal_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}'
                | '\u{200E}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

fn escape_terminal_with(s: &str, preserve_newlines_tabs: bool) -> Cow<'_, str> {
    let needs_escape = |c: char| -> bool {
        if preserve_newlines_tabs && (c == '\n' || c == '\t') {
            return false;
        }
        is_unsafe_terminal_char(c)
    };
    if !s.chars().any(needs_escape) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' if preserve_newlines_tabs => out.push('\n'),
            '\t' if preserve_newlines_tabs => out.push('\t'),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ if is_unsafe_terminal_char(c) => out.extend(c.escape_unicode()),
            _ => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// Escapes terminal control, Bidi override, and tag characters in single-line human CLI text.
pub fn escape_terminal_text(s: &str) -> Cow<'_, str> {
    escape_terminal_with(s, false)
}

/// Escapes terminal control, Bidi override, and tag characters while keeping `\n` and `\t`.
pub fn escape_terminal_multiline(s: &str) -> Cow<'_, str> {
    escape_terminal_with(s, true)
}

/// Escapes a path's display string for safe human terminal printing.
pub fn escape_output_path(path: &Path) -> String {
    escape_terminal_text(&path.display().to_string()).into_owned()
}

/// Returns `true` when an I/O error indicates the downstream pipe reader closed
/// early (`EPIPE` on Unix; `ERROR_BROKEN_PIPE` / `ERROR_NO_DATA` on Windows).
pub fn is_broken_pipe_io_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::BrokenPipe
}

fn parse_os_error_code(msg: &str) -> Option<i32> {
    let marker = "(os error ";
    let mut rest = msg;
    while let Some(idx) = rest.find(marker) {
        let after = &rest[idx + marker.len()..];
        if let Some(end) = after.find(')') {
            if let Ok(code) = after[..end].trim().parse::<i32>() {
                return Some(code);
            }
        }
        rest = after;
    }
    None
}

/// Returns `true` if a panic message represents a stdout `BrokenPipe` write
/// failure across Unix (`EPIPE` / os error 32) and Windows (`ERROR_BROKEN_PIPE`
/// 109 / `ERROR_NO_DATA` 232), including localized OS error messages.
pub fn is_broken_pipe_panic_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    // Never mask stderr write failures (e.g. while reporting a real CLI error).
    if lower.contains("failed printing to stderr") {
        return false;
    }
    if lower.contains("broken pipe")
        || lower.contains("brokenpipe")
        || lower.contains("the pipe is being closed")
        || lower.contains("the pipe has been ended")
    {
        return true;
    }
    if let Some(code) = parse_os_error_code(&lower) {
        if io::Error::from_raw_os_error(code).kind() == io::ErrorKind::BrokenPipe {
            return true;
        }
        if lower.contains("failed printing to stdout") && code == 32 {
            return true;
        }
    }
    false
}

/// Returns `true` if a panic payload originated from a stdout `BrokenPipe`.
pub fn is_broken_pipe_panic_payload(payload: &(dyn Any + Send)) -> bool {
    if let Some(err) = payload.downcast_ref::<io::Error>() {
        return is_broken_pipe_io_error(err);
    }
    if let Some(msg) = payload.downcast_ref::<&str>() {
        return is_broken_pipe_panic_message(msg);
    }
    if let Some(msg) = payload.downcast_ref::<String>() {
        return is_broken_pipe_panic_message(msg);
    }
    false
}

/// Installs a process-wide panic hook that suppresses panic diagnostics for
/// stdout `BrokenPipe` panics (such as `println!`/`print!` when piped into
/// `head` or another early-closing reader) while delegating every other panic
/// to the default hook unchanged.
///
/// Under `panic = "abort"` (such as the `--release` profile), returning from a
/// panic hook immediately aborts the process with a non-zero signal before
/// `catch_unwind` can run, so this hook exits cleanly with status `0`.
/// Under `panic = "unwind"`, the hook returns silently so `catch_unwind` in
/// `main` unwinds destructors and exits with status `0`.
pub fn install_broken_pipe_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if is_broken_pipe_panic_payload(info.payload()) {
            #[cfg(panic = "abort")]
            #[expect(
                clippy::disallowed_methods,
                reason = "exit 0 cleanly on stdout BrokenPipe under panic=abort where catch_unwind cannot run"
            )]
            std::process::exit(0);
            #[cfg(not(panic = "abort"))]
            return;
        }
        default_hook(info);
    }));
}

/// Runs `f`, converting any stdout `BrokenPipe` panic into exit code `0` while
/// mapping any non-`BrokenPipe` panic to `EXIT_PANIC` (`101`, non-zero).
pub fn run_with_broken_pipe_guard_code<F>(f: F) -> u8
where
    F: FnOnce() -> u8 + UnwindSafe,
{
    match std::panic::catch_unwind(f) {
        Ok(code) => code,
        Err(payload) => {
            if is_broken_pipe_panic_payload(payload.as_ref()) {
                0
            } else {
                EXIT_PANIC
            }
        }
    }
}

/// Runs `f` inside `run_with_broken_pipe_guard_code` and converts the result
/// into an `ExitCode`.
pub fn run_with_broken_pipe_guard<F>(f: F) -> ExitCode
where
    F: FnOnce() -> u8 + UnwindSafe,
{
    ExitCode::from(run_with_broken_pipe_guard_code(f))
}

/// Writes `bytes` to `writer` and flushes.
/// Returns `Ok(false)` on `BrokenPipe`, `Ok(true)` on full success, or `Err`
/// for any non-`BrokenPipe` I/O error.
pub fn write_bytes_to<W: Write>(writer: &mut W, bytes: &[u8]) -> io::Result<bool> {
    if let Err(err) = writer.write_all(bytes) {
        if is_broken_pipe_io_error(&err) {
            return Ok(false);
        }
        return Err(err);
    }
    if let Err(err) = writer.flush() {
        if is_broken_pipe_io_error(&err) {
            return Ok(false);
        }
        return Err(err);
    }
    Ok(true)
}

/// Writes `line` followed by `\n` to `writer`.
/// Returns `Ok(false)` on `BrokenPipe`, `Ok(true)` on success, or `Err` for
/// any other I/O error.
pub fn write_line_to<W: Write>(writer: &mut W, line: &str) -> io::Result<bool> {
    if let Err(err) = writer.write_all(line.as_bytes()) {
        if is_broken_pipe_io_error(&err) {
            return Ok(false);
        }
        return Err(err);
    }
    if let Err(err) = writer.write_all(b"\n") {
        if is_broken_pipe_io_error(&err) {
            return Ok(false);
        }
        return Err(err);
    }
    Ok(true)
}

/// Flushes `writer`, treating `BrokenPipe` as `Ok(())` and returning any other
/// I/O error.
pub fn flush_ignoring_broken_pipe<W: Write>(writer: &mut W) -> io::Result<()> {
    match writer.flush() {
        Ok(()) => Ok(()),
        Err(err) if is_broken_pipe_io_error(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

/// Writes raw bytes to stdout and flushes, returning `Ok(false)` on `BrokenPipe`.
pub fn write_stdout_bytes(bytes: &[u8]) -> io::Result<bool> {
    let mut out = io::stdout().lock();
    write_bytes_to(&mut out, bytes)
}

/// Writes a string to stdout and flushes, returning `Ok(false)` on `BrokenPipe`.
pub fn write_stdout_str(s: &str) -> io::Result<bool> {
    write_stdout_bytes(s.as_bytes())
}

/// Writes a line (with trailing `\n`) to stdout, returning `Ok(false)` on `BrokenPipe`.
pub fn write_stdout_line(s: &str) -> io::Result<bool> {
    let mut out = io::stdout().lock();
    write_line_to(&mut out, s)
}

/// Flushes stdout safely, ignoring `BrokenPipe` while surfacing other I/O errors.
pub fn flush_stdout_ignoring_broken_pipe() -> io::Result<()> {
    let mut out = io::stdout().lock();
    flush_ignoring_broken_pipe(&mut out)
}

/// Pre-write and post-write SHA-256 digests emitted on mutating CLI `--json` responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteHashes {
    pub sha256_before: Option<String>,
    pub sha256_after: Option<String>,
}

impl WriteHashes {
    /// Derives `sha256_before` and `sha256_after` from an optional [`SaveReport`], falling back
    /// to hashing `dest` on disk for `--dry-run` (with `sha256_after: None`).
    pub fn from_commit(dest: &Path, dry_run: bool, save_rep: Option<&SaveReport>) -> Self {
        if let Some(rep) = save_rep {
            return Self {
                sha256_before: rep.sha256_before.clone(),
                sha256_after: Some(rep.sha256_after.clone()),
            };
        }
        let sha256_before = if dest.exists() {
            sha256_file_hex(dest).ok()
        } else {
            None
        };
        Self {
            sha256_before: sha256_before.clone(),
            sha256_after: if dry_run { None } else { sha256_before },
        }
    }
}

/// Serializes `payload` as a JSON object and attaches top-level `sha256_before` and `sha256_after`.
pub fn attach_write_hashes<T: Serialize>(
    payload: &T,
    hashes: &WriteHashes,
) -> Result<Value, String> {
    let mut val = serde_json::to_value(payload).map_err(|e| e.to_string())?;
    let obj = val
        .as_object_mut()
        .ok_or_else(|| "write JSON payload must serialize to a JSON object".to_string())?;
    obj.insert(
        "sha256_before".to_string(),
        serde_json::to_value(&hashes.sha256_before).map_err(|e| e.to_string())?,
    );
    obj.insert(
        "sha256_after".to_string(),
        serde_json::to_value(&hashes.sha256_after).map_err(|e| e.to_string())?,
    );
    Ok(val)
}

/// Serializes `payload` with explicit [`WriteHashes`] and prints pretty JSON to stdout.
pub fn emit_write_json_with_hashes<T: Serialize>(
    payload: &T,
    hashes: &WriteHashes,
) -> Result<(), String> {
    let val = attach_write_hashes(payload, hashes)?;
    let s = serde_json::to_string_pretty(&val).map_err(|e| e.to_string())?;
    println!("{s}");
    Ok(())
}

/// Serializes `payload` with `sha256_before` / `sha256_after` derived from `save_rep`
/// (or `dest` on `--dry-run`) and prints pretty JSON to stdout.
pub fn emit_write_json<T: Serialize>(
    payload: &T,
    dest: &Path,
    dry_run: bool,
    save_rep: Option<&SaveReport>,
) -> Result<(), String> {
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep);
    emit_write_json_with_hashes(payload, &hashes)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingWriter {
        fail_on_write: Option<io::ErrorKind>,
        fail_on_flush: Option<io::ErrorKind>,
        written: Vec<u8>,
    }

    impl Write for FailingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some(kind) = self.fail_on_write {
                return Err(io::Error::new(kind, "simulated write failure"));
            }
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if let Some(kind) = self.fail_on_flush {
                return Err(io::Error::new(kind, "simulated flush failure"));
            }
            Ok(())
        }
    }

    #[test]
    fn classifies_broken_pipe_panic_messages_cross_platform() {
        assert!(is_broken_pipe_panic_message(
            "failed printing to stdout: Broken pipe (os error 32)"
        ));
        assert!(is_broken_pipe_panic_message(
            "failed printing to stdout: 断开的管道 (os error 32)"
        ));
        assert!(is_broken_pipe_panic_message(
            "failed printing to stdout: The pipe is being closed. (os error 232)"
        ));
        assert!(is_broken_pipe_panic_message(
            "failed printing to stdout: The pipe has been ended. (os error 109)"
        ));
        assert!(is_broken_pipe_panic_message(
            "called `Result::unwrap()` on an `Err` value: Os { code: 32, kind: BrokenPipe, message: \"Broken pipe\" }"
        ));

        // Non-BrokenPipe or stderr panics must NOT be suppressed.
        assert!(!is_broken_pipe_panic_message(
            "failed printing to stderr: Broken pipe (os error 32)"
        ));
        assert!(!is_broken_pipe_panic_message(
            "failed printing to stdout: No space left on device (os error 28)"
        ));
        assert!(!is_broken_pipe_panic_message(
            "failed printing to stdout: Permission denied (os error 13)"
        ));
        assert!(!is_broken_pipe_panic_message(
            "index out of bounds: the len is 3 but the index is 5"
        ));
        assert!(!is_broken_pipe_panic_message("unexpected internal error"));
    }

    #[test]
    fn classifies_broken_pipe_panic_payload_types() {
        let bp_string: Box<dyn Any + Send> =
            Box::new("failed printing to stdout: Broken pipe (os error 32)".to_string());
        assert!(is_broken_pipe_panic_payload(bp_string.as_ref()));

        let bp_str: Box<dyn Any + Send> =
            Box::new("failed printing to stdout: Broken pipe (os error 32)");
        assert!(is_broken_pipe_panic_payload(bp_str.as_ref()));

        let bp_io: Box<dyn Any + Send> = Box::new(io::Error::from(io::ErrorKind::BrokenPipe));
        assert!(is_broken_pipe_panic_payload(bp_io.as_ref()));

        let other_io: Box<dyn Any + Send> =
            Box::new(io::Error::from(io::ErrorKind::PermissionDenied));
        assert!(!is_broken_pipe_panic_payload(other_io.as_ref()));

        let other_msg: Box<dyn Any + Send> = Box::new("real assertion failure".to_string());
        assert!(!is_broken_pipe_panic_payload(other_msg.as_ref()));

        let other_type: Box<dyn Any + Send> = Box::new(42i32);
        assert!(!is_broken_pipe_panic_payload(other_type.as_ref()));
    }

    #[test]
    fn safe_writers_suppress_only_broken_pipe_and_propagate_other_errors() {
        let mut ok_writer = Vec::new();
        assert_eq!(write_bytes_to(&mut ok_writer, b"hello").unwrap(), true);
        assert_eq!(ok_writer, b"hello");

        let mut line_writer = Vec::new();
        assert_eq!(
            write_line_to(&mut line_writer, "Global Circulation (GC)").unwrap(),
            true
        );
        assert_eq!(line_writer, b"Global Circulation (GC)\n");

        let mut bp_write = FailingWriter {
            fail_on_write: Some(io::ErrorKind::BrokenPipe),
            fail_on_flush: None,
            written: Vec::new(),
        };
        assert_eq!(write_bytes_to(&mut bp_write, b"hello").unwrap(), false);
        assert_eq!(write_line_to(&mut bp_write, "hello").unwrap(), false);

        let mut bp_flush = FailingWriter {
            fail_on_write: None,
            fail_on_flush: Some(io::ErrorKind::BrokenPipe),
            written: Vec::new(),
        };
        assert_eq!(write_bytes_to(&mut bp_flush, b"hello").unwrap(), false);
        assert!(flush_ignoring_broken_pipe(&mut bp_flush).is_ok());

        let mut perm_write = FailingWriter {
            fail_on_write: Some(io::ErrorKind::PermissionDenied),
            fail_on_flush: None,
            written: Vec::new(),
        };
        assert_eq!(
            write_bytes_to(&mut perm_write, b"hello")
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            write_line_to(&mut perm_write, "hello").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );

        let mut perm_flush = FailingWriter {
            fail_on_write: None,
            fail_on_flush: Some(io::ErrorKind::PermissionDenied),
            written: Vec::new(),
        };
        assert_eq!(
            write_bytes_to(&mut perm_flush, b"hello")
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            flush_ignoring_broken_pipe(&mut perm_flush)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn guard_maps_broken_pipe_panic_to_zero_and_real_panic_to_nonzero() {
        assert_eq!(run_with_broken_pipe_guard_code(|| 0), 0);
        assert_eq!(run_with_broken_pipe_guard_code(|| 2), 2);
        assert_eq!(run_with_broken_pipe_guard_code(|| 3), 3);

        let bp_code = run_with_broken_pipe_guard_code(|| {
            panic!("failed printing to stdout: Broken pipe (os error 32)");
        });
        assert_eq!(bp_code, 0);

        let bp_io_code = run_with_broken_pipe_guard_code(|| {
            std::panic::panic_any(io::Error::from(io::ErrorKind::BrokenPipe));
        });
        assert_eq!(bp_io_code, 0);

        let real_panic_code = run_with_broken_pipe_guard_code(|| {
            panic!("simulated non-broken-pipe internal bug");
        });
        assert_eq!(real_panic_code, EXIT_PANIC);
        assert_ne!(real_panic_code, 0);

        let stderr_bp_code = run_with_broken_pipe_guard_code(|| {
            panic!("failed printing to stderr: Broken pipe (os error 32)");
        });
        assert_eq!(stderr_bp_code, EXIT_PANIC);
    }

    #[test]
    fn write_hashes_attach_preserves_existing_keys_and_handles_dry_run() {
        use std::path::PathBuf;

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_output_hash_test");
        let dir = _dir_guard.path();
        let file = dir.join("sample.docx");
        std::fs::write(&file, b"dummy docx payload").unwrap();
        let disk_hash = sha256_file_hex(&file).unwrap();

        let dry = WriteHashes::from_commit(&file, true, None);
        assert_eq!(dry.sha256_before.as_deref(), Some(disk_hash.as_str()));
        assert_eq!(dry.sha256_after, None);

        let missing = dir.join("missing.docx");
        let dry_missing = WriteHashes::from_commit(&missing, true, None);
        assert_eq!(dry_missing.sha256_before, None);
        assert_eq!(dry_missing.sha256_after, None);

        let rep = SaveReport {
            destination: PathBuf::from(&file),
            backup_path: None,
            bytes_written: 42,
            raw_copied_entries: 1,
            rewritten_entries: 1,
            sha256_before: Some("a".repeat(64)),
            sha256_after: "b".repeat(64),
        };
        let committed = WriteHashes::from_commit(&file, false, Some(&rep));
        let payload = serde_json::json!({
            "action": "replace",
            "para_idx": 2,
            "dry_run": false,
        });
        let merged = attach_write_hashes(&payload, &committed).unwrap();
        assert_eq!(merged["action"], "replace");
        assert_eq!(merged["para_idx"], 2);
        assert_eq!(merged["dry_run"], false);
        assert_eq!(merged["sha256_before"], "a".repeat(64));
        assert_eq!(merged["sha256_after"], "b".repeat(64));

        let dry_merged = attach_write_hashes(&payload, &dry).unwrap();
        assert_eq!(dry_merged["sha256_before"], disk_hash);
        assert!(dry_merged["sha256_after"].is_null());
    }

    #[test]
    fn issue_415_terminal_escape_neutralizes_ansi_bidi_and_preserves_unicode_prose() {
        let dirty = "ok\x1b[31mRED\x1b[0m\rspoof\nline\tcol\u{202E}rlo\u{2066}lri\u{2069}\u{009B}c1\u{E0001}tag";
        let single = escape_terminal_text(dirty);
        assert!(!single.contains('\x1b'));
        assert!(!single.contains('\r'));
        assert!(!single.contains('\n'));
        assert!(!single.contains('\t'));
        assert!(!single.contains('\u{202E}'));
        assert!(!single.contains('\u{2066}'));
        assert!(!single.contains('\u{009B}'));
        assert!(!single.contains('\u{E0001}'));
        assert!(single.contains("\\u{1b}[31mRED"));
        assert!(single.contains("\\rspoof\\nline\\tcol"));
        assert!(single.contains("\\u{202e}"));

        let multi = escape_terminal_multiline("a\nb\tc\r\x1b[0m\u{202E}");
        assert_eq!(multi, "a\nb\tc\\r\\u{1b}[0m\\u{202e}");

        let clean = "Normal ASCII 中文测试 α ≤ β ± ∞ 1970–2020 −3.5";
        assert!(matches!(escape_terminal_text(clean), Cow::Borrowed(_)));
        assert_eq!(escape_terminal_text(clean), clean);
        assert_eq!(
            escape_output_path(Path::new("dir/foo\x1b[2Jbar.docx")),
            "dir/foo\\u{1b}[2Jbar.docx"
        );
    }
}
