#[cfg(target_os = "macos")]
pub mod macos;
pub mod offline;
#[cfg(any(target_os = "windows", test))]
pub mod windows;

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use offline::OfflineWordBridge;

/// Physical page and line number reported by a live Microsoft Word instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageLine {
    pub page: i32,
    pub line: i32,
}

/// Summary returned after refreshing live Word fields across document story ranges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldSyncBridgeReport {
    pub updated_via: String,
    pub stories_updated: usize,
    pub fields_updated: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zotero_running: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("I/O error communicating with Word: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid document path: {0}")]
    InvalidPath(String),
    #[error("Word automation failed: {0}")]
    Automation(String),
    #[error("live Word page/line lookup is unavailable in offline/headless environments")]
    UnsupportedPlatform,
    #[error("Word/Zotero bridge unavailable: {0}")]
    NotAvailable(String),
}

/// Cross-platform coordination interface with a live Microsoft Word instance.
pub trait WordBridge {
    fn is_live(&self) -> bool;
    fn save_and_close(&self, doc_path: &Path) -> Result<bool, BridgeError>;
    fn reopen(&self, doc_path: &Path) -> Result<(), BridgeError>;
    fn locate_phrase(&self, doc_path: &Path, phrase: &str)
    -> Result<Option<PageLine>, BridgeError>;
    fn export_pdf(&self, doc_path: &Path, out_pdf: &Path) -> Result<(), BridgeError>;
    fn sync_fields(&self, doc_path: &Path) -> Result<FieldSyncBridgeReport, BridgeError>;
}

/// Returns the platform-appropriate bridge when `live` is enabled, or `OfflineWordBridge`.
pub fn select_bridge(live: bool) -> Box<dyn WordBridge> {
    if !live {
        return Box::new(OfflineWordBridge);
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacOsWordBridge)
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WindowsWordBridge)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Box::new(OfflineWordBridge)
    }
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", test)),
    allow(dead_code)
)]
const MAX_PIPE_CAPTURE_BYTES: usize = 4 * 1024 * 1024;

#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", test)),
    allow(dead_code)
)]
fn drain_pipe_capped<R: Read>(mut reader: R, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    let mut captured = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if captured.len() < max_bytes {
            let keep = n.min(max_bytes - captured.len());
            captured.extend_from_slice(&buf[..keep]);
        }
    }
    Ok(captured)
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", test)),
    allow(dead_code)
)]
fn join_pipe_thread(
    handle: Option<thread::JoinHandle<std::io::Result<Vec<u8>>>>,
) -> Result<Vec<u8>, BridgeError> {
    let Some(h) = handle else {
        return Ok(Vec::new());
    };
    match h.join() {
        Ok(res) => res.map_err(BridgeError::Io),
        Err(_) => Err(BridgeError::Automation(
            "pipe reader thread panicked while draining child output".to_string(),
        )),
    }
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", test)),
    allow(dead_code)
)]
pub(crate) fn run_command_with_timeout(
    cmd: Command,
    timeout: Duration,
) -> Result<Output, BridgeError> {
    run_command_with_timeout_and_cap(cmd, timeout, MAX_PIPE_CAPTURE_BYTES)
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", test)),
    allow(dead_code)
)]
pub(crate) fn run_command_with_timeout_and_cap(
    mut cmd: Command,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Output, BridgeError> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let stdout_handle = child
        .stdout
        .take()
        .map(|out| thread::spawn(move || drain_pipe_capped(out, max_bytes)));
    let stderr_handle = child
        .stderr
        .take()
        .map(|err| thread::spawn(move || drain_pipe_capped(err, max_bytes)));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(BridgeError::Automation(format!(
                        "Word automation timed out after {}s (dismiss any modal dialog in Microsoft Word)",
                        timeout.as_secs()
                    )));
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(BridgeError::Io(e));
            }
        }
    };

    // Always join both reader threads before returning so handles/threads never leak.
    let stdout_res = join_pipe_thread(stdout_handle);
    let stderr_res = join_pipe_thread(stderr_handle);

    let status = status?;
    Ok(Output {
        status,
        stdout: stdout_res?,
        stderr: stderr_res?,
    })
}

/// Probes whether a local Zotero Desktop Connector HTTP server is listening on `127.0.0.1:<port>`.
pub fn probe_zotero_connector(port: u16) -> Result<(), BridgeError> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_millis(1200)).map_err(|e| {
            BridgeError::NotAvailable(format!(
                "cannot reach Zotero Connector on 127.0.0.1:{port} ({e})"
            ))
        })?;
    stream.set_read_timeout(Some(Duration::from_millis(1500)))?;
    stream.set_write_timeout(Some(Duration::from_millis(1500)))?;

    let req = format!(
        "GET /connector/ping HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.windows(4).any(|w| w == b"\r\n\r\n") || raw.windows(2).any(|w| w == b"\n\n")
                {
                    break;
                }
                if raw.len() >= 16 * 1024 {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset
                ) && !raw.is_empty() =>
            {
                break;
            }
            Err(e) => return Err(BridgeError::Io(e)),
        }
    }

    let hdr_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n"))
        .unwrap_or(raw.len());
    let hdr_str = std::str::from_utf8(&raw[..hdr_end]).map_err(|e| {
        BridgeError::Automation(format!("non-UTF-8 response from Zotero Connector: {e}"))
    })?;
    let status_line = hdr_str.lines().next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| {
            BridgeError::Automation(format!(
                "invalid HTTP status from Zotero Connector on port {port}: '{status_line}'"
            ))
        })?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(BridgeError::NotAvailable(format!(
            "Zotero Connector /connector/ping on port {port} returned HTTP {status}"
        )))
    }
}

pub(crate) fn absolutize_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    }
}

pub(crate) fn move_file_cross_fs(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst)?;
            let _ = fs::remove_file(src);
            Ok(())
        }
    }
}

pub(crate) fn export_pdf_libreoffice(doc_path: &Path, out_pdf: &Path) -> Result<(), BridgeError> {
    if !doc_path.exists() {
        return Err(BridgeError::InvalidPath(doc_path.display().to_string()));
    }
    if let Some(parent) = out_pdf.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let abs_doc = fs::canonicalize(doc_path).unwrap_or_else(|_| absolutize_path(doc_path));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_dir = std::env::temp_dir().join(format!("wordx-lo-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&tmp_dir)?;
    let _guard = TempDirGuard(tmp_dir.clone());

    #[allow(unused_mut)]
    let mut candidates = vec!["soffice", "libreoffice"];
    #[cfg(target_os = "macos")]
    candidates.push("/Applications/LibreOffice.app/Contents/MacOS/soffice");
    #[cfg(target_os = "windows")]
    {
        candidates.push(r"C:\Program Files\LibreOffice\program\soffice.exe");
        candidates.push(r"C:\Program Files (x86)\LibreOffice\program\soffice.exe");
    }

    let mut any_binary_found = false;
    let mut last_err: Option<String> = None;

    for bin in candidates {
        let mut cmd = Command::new(bin);
        cmd.args(["--headless", "--convert-to", "pdf", "--outdir"])
            .arg(&tmp_dir)
            .arg(&abs_doc);

        match run_command_with_timeout(cmd, Duration::from_secs(60)) {
            Ok(out) => {
                any_binary_found = true;
                if out.status.success() {
                    let expected = abs_doc
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(|stem| tmp_dir.join(format!("{stem}.pdf")));
                    let produced = expected.filter(|p| p.exists()).or_else(|| {
                        fs::read_dir(&tmp_dir).ok().and_then(|rd| {
                            rd.flatten().map(|e| e.path()).find(|p| {
                                p.extension()
                                    .and_then(|e| e.to_str())
                                    .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
                            })
                        })
                    });
                    if let Some(pdf_src) = produced {
                        move_file_cross_fs(&pdf_src, out_pdf)?;
                        return Ok(());
                    }
                    last_err = Some(format!(
                        "{bin} exited cleanly but produced no PDF in {}",
                        tmp_dir.display()
                    ));
                } else {
                    last_err = Some(format!("{bin} exited with status {}", out.status));
                }
            }
            Err(BridgeError::Io(e)) if e.kind() == ErrorKind::NotFound => continue,
            Err(BridgeError::Automation(msg)) => {
                any_binary_found = true;
                last_err = Some(format!("{bin} PDF conversion timed out: {msg}"));
            }
            Err(e) => {
                last_err = Some(format!("failed to launch {bin}: {e}"));
            }
        }
    }

    if any_binary_found {
        Err(BridgeError::Automation(last_err.unwrap_or_else(|| {
            "LibreOffice PDF conversion failed".to_string()
        })))
    } else {
        Err(BridgeError::UnsupportedPlatform)
    }
}

fn parse_page_suffix(path: &Path) -> usize {
    path.file_stem()
        .and_then(|s| s.to_str())
        .and_then(|stem| stem.rsplit('-').next())
        .and_then(|num| num.parse::<usize>().ok())
        .unwrap_or(usize::MAX)
}

fn collect_sorted_page_pngs(out_dir: &Path) -> Result<Vec<PathBuf>, BridgeError> {
    let mut pages = Vec::new();
    for entry in fs::read_dir(out_dir)? {
        let path = entry?.path();
        let is_page_png = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.starts_with("page-") && name.ends_with(".png"));
        if is_page_png {
            pages.push(path);
        }
    }
    pages.sort_by(|a, b| {
        parse_page_suffix(a)
            .cmp(&parse_page_suffix(b))
            .then_with(|| a.cmp(b))
    });
    Ok(pages)
}

/// Renders pages of `pdf_path` into PNG images inside `out_dir` at `dpi`.
/// Uses `pdftoppm -png -r <dpi>` first, falling back on macOS to `qlmanage -t` / `sips`.
/// All child stdout/stderr streams are strictly redirected to `Stdio::null()`.
pub fn render_pdf_pages(
    pdf_path: &Path,
    out_dir: &Path,
    dpi: u32,
) -> Result<Vec<PathBuf>, BridgeError> {
    if !pdf_path.exists() {
        return Err(BridgeError::InvalidPath(pdf_path.display().to_string()));
    }
    if dpi == 0 {
        return Err(BridgeError::Automation(
            "DPI must be greater than 0".to_string(),
        ));
    }

    fs::create_dir_all(out_dir)?;

    // Clear any stale page-*.png in out_dir before rendering.
    if let Ok(existing) = collect_sorted_page_pngs(out_dir) {
        for p in existing {
            let _ = fs::remove_file(p);
        }
    }

    let prefix = out_dir.join("page");
    let dpi_str = dpi.to_string();
    let pdftoppm_status = Command::new("pdftoppm")
        .arg("-png")
        .arg("-r")
        .arg(&dpi_str)
        .arg(pdf_path)
        .arg(&prefix)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    if let Ok(st) = pdftoppm_status {
        if st.success() {
            let pages = collect_sorted_page_pngs(out_dir)?;
            if !pages.is_empty() {
                return Ok(pages);
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let size_px = dpi.saturating_mul(11).max(512).to_string();
        let ql_status = Command::new("qlmanage")
            .args(["-t", "-s", &size_px, "-o"])
            .arg(out_dir)
            .arg(pdf_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        if let Ok(st) = ql_status {
            if st.success() {
                if let Some(fname) = pdf_path.file_name().and_then(|n| n.to_str()) {
                    let ql_out = out_dir.join(format!("{fname}.png"));
                    if ql_out.exists() {
                        let dest = out_dir.join("page-1.png");
                        move_file_cross_fs(&ql_out, &dest)?;
                        return Ok(vec![dest]);
                    }
                }
            }
        }

        let sips_dest = out_dir.join("page-1.png");
        let sips_status = Command::new("sips")
            .args(["-s", "format", "png"])
            .arg(pdf_path)
            .arg("--out")
            .arg(&sips_dest)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        if let Ok(st) = sips_status {
            if st.success() && sips_dest.exists() {
                return Ok(vec![sips_dest]);
            }
        }
    }

    Err(BridgeError::Automation(
        "no PDF page rasterizer available or conversion failed (tried pdftoppm / macOS qlmanage / sips)"
            .to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_bridge_returns_safe_defaults() {
        let bridge = select_bridge(false);
        assert!(!bridge.is_live());
        let sample = Path::new("sample.docx");
        assert!(!bridge.save_and_close(sample).unwrap());
        bridge.reopen(sample).unwrap();
        assert!(matches!(
            bridge.locate_phrase(sample, "test"),
            Err(BridgeError::UnsupportedPlatform)
        ));
        assert!(matches!(
            bridge.sync_fields(sample),
            Err(BridgeError::NotAvailable(_))
        ));
    }

    #[test]
    fn probes_mock_and_closed_zotero_connector_ports() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let live_port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
            let _ = stream.flush();
        });
        probe_zotero_connector(live_port).unwrap();
        handle.join().unwrap();

        let dead = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = dead.local_addr().unwrap().port();
        drop(dead);
        assert!(matches!(
            probe_zotero_connector(closed_port),
            Err(BridgeError::NotAvailable(_))
        ));
    }

    #[test]
    fn export_pdf_and_render_pages_validate_missing_inputs_and_zero_dpi() {
        let bridge = select_bridge(false);
        let missing = Path::new("/nonexistent/wordx_missing_doc.docx");
        let out_pdf = std::env::temp_dir().join("wordx_unused_out.pdf");
        assert!(matches!(
            bridge.export_pdf(missing, &out_pdf),
            Err(BridgeError::InvalidPath(_))
        ));

        let missing_pdf = Path::new("/nonexistent/wordx_missing.pdf");
        let out_dir = std::env::temp_dir().join("wordx_unused_pages");
        assert!(matches!(
            render_pdf_pages(missing_pdf, &out_dir, 150),
            Err(BridgeError::InvalidPath(_))
        ));

        // Zero DPI check with an existing dummy file.
        let dummy = std::env::temp_dir().join(format!("wordx-dummy-{}.pdf", std::process::id()));
        fs::write(&dummy, b"%PDF-1.4\n%%EOF\n").unwrap();
        let err = render_pdf_pages(&dummy, &out_dir, 0);
        let _ = fs::remove_file(&dummy);
        assert!(matches!(err, Err(BridgeError::Automation(_))));
    }

    #[test]
    fn sorts_rendered_page_filenames_numerically() {
        let dir = std::env::temp_dir().join(format!("wordx-sort-test-{}", std::process::id()));
        let _guard = TempDirGuard(dir.clone());
        fs::create_dir_all(&dir).unwrap();
        for n in [10, 2, 1] {
            fs::write(dir.join(format!("page-{n}.png")), b"png").unwrap();
        }
        let sorted = collect_sorted_page_pngs(&dir).unwrap();
        let names: Vec<String> = sorted
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["page-1.png", "page-2.png", "page-10.png"]);
    }

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_handles_success_and_timeout() {
        let mut ok_cmd = Command::new("sh");
        ok_cmd.args(["-c", "printf 'hello'"]);
        let out = run_command_with_timeout(ok_cmd, Duration::from_secs(2)).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b"hello");

        let mut slow_cmd = Command::new("sh");
        slow_cmd.args(["-c", "sleep 2"]);
        let err = run_command_with_timeout(slow_cmd, Duration::from_millis(80)).unwrap_err();
        assert!(
            matches!(err, BridgeError::Automation(ref m) if m.contains("timed out")),
            "unexpected timeout error: {err:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_drains_large_pipes_and_caps_rss() {
        // Emit >64 KiB on both stdout and stderr concurrently to catch pipe buffer deadlocks.
        let mut large_cmd = Command::new("sh");
        large_cmd.args([
            "-c",
            "dd if=/dev/zero bs=1024 count=128 2>/dev/null | tr '\\0' 'A'; dd if=/dev/zero bs=1024 count=128 2>/dev/null | tr '\\0' 'B' >&2",
        ]);
        let out = run_command_with_timeout(large_cmd, Duration::from_secs(5)).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 128 * 1024);
        assert_eq!(out.stderr.len(), 128 * 1024);

        let mut capped_cmd = Command::new("sh");
        capped_cmd.args([
            "-c",
            "dd if=/dev/zero bs=1024 count=128 2>/dev/null | tr '\\0' 'A'; dd if=/dev/zero bs=1024 count=128 2>/dev/null | tr '\\0' 'B' >&2",
        ]);
        let capped =
            run_command_with_timeout_and_cap(capped_cmd, Duration::from_secs(5), 4096).unwrap();
        assert!(capped.status.success());
        assert_eq!(capped.stdout.len(), 4096);
        assert_eq!(capped.stderr.len(), 4096);
    }

    #[cfg(windows)]
    #[test]
    fn run_command_with_timeout_drains_large_pipes_caps_rss_and_reaps_timeout() {
        // Emit >64 KiB on both stdout and stderr concurrently so an undrained pipe would deadlock.
        let ps_large =
            "[Console]::Out.Write(('A' * 131072)); [Console]::Error.Write(('B' * 131072))";
        let mut large_cmd = Command::new("powershell");
        large_cmd.args(["-NoProfile", "-NonInteractive", "-Command", ps_large]);
        let out = run_command_with_timeout(large_cmd, Duration::from_secs(10)).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 131_072);
        assert_eq!(out.stderr.len(), 131_072);
        assert!(out.stdout.iter().all(|&b| b == b'A'));
        assert!(out.stderr.iter().all(|&b| b == b'B'));

        // Verify per-stream cap continues draining to EOF without deadlock or memory spike.
        let mut capped_cmd = Command::new("powershell");
        capped_cmd.args(["-NoProfile", "-NonInteractive", "-Command", ps_large]);
        let capped =
            run_command_with_timeout_and_cap(capped_cmd, Duration::from_secs(10), 4096).unwrap();
        assert!(capped.status.success());
        assert_eq!(capped.stdout.len(), 4096);
        assert_eq!(capped.stderr.len(), 4096);

        // Verify timeout kills + reaps the direct child cleanly.
        let mut slow_cmd = Command::new("powershell");
        slow_cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 10",
        ]);
        let started = Instant::now();
        let err = run_command_with_timeout(slow_cmd, Duration::from_millis(200)).unwrap_err();
        assert!(
            matches!(err, BridgeError::Automation(ref m) if m.contains("timed out")),
            "unexpected timeout error: {err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
