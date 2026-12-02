use std::any::Any;
use std::io::{self, Write};
use std::panic::UnwindSafe;
use std::process::ExitCode;

pub const EXIT_PANIC: u8 = 101;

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
}
