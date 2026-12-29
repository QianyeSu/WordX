#[cfg(any(target_os = "macos", target_os = "windows", test))]
mod dirty;
#[cfg(any(target_os = "macos", test))]
pub mod macos;
pub mod offline;
#[cfg(any(target_os = "windows", test))]
pub mod windows;

#[cfg(any(target_os = "windows", test))]
use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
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
    fn locate_phrases(
        &self,
        doc_path: &Path,
        phrases: &[&str],
    ) -> Result<Vec<Option<PageLine>>, BridgeError> {
        let mut results = Vec::with_capacity(phrases.len());
        for phrase in phrases {
            results.push(self.locate_phrase(doc_path, phrase)?);
        }
        Ok(results)
    }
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

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TempDirGuard(pub(crate) PathBuf);

impl TempDirGuard {
    pub(crate) fn create_unique(prefix: &str) -> std::io::Result<Self> {
        let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("{prefix}-{}-{nanos}-{seq}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    #[expect(
        clippy::disallowed_methods,
        reason = "Drop cleanup of TempDirGuard's own private staging directory"
    )]
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const MAX_PIPE_CAPTURE_BYTES: usize = 4 * 1024 * 1024;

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

struct PipeDrainer {
    rx: mpsc::Receiver<std::io::Result<Vec<u8>>>,
    handle: thread::JoinHandle<()>,
}

fn spawn_pipe_drainer<R: Read + Send + 'static>(
    reader: Option<R>,
    max_bytes: usize,
) -> Option<PipeDrainer> {
    let reader = reader?;
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || {
        let _ = tx.send(drain_pipe_capped(reader, max_bytes));
    });
    Some(PipeDrainer { rx, handle })
}

fn finish_pipe_drainer(
    drainer: Option<PipeDrainer>,
    deadline: Instant,
) -> Result<Vec<u8>, BridgeError> {
    let Some(drainer) = drainer else {
        return Ok(Vec::new());
    };
    let wait = deadline.saturating_duration_since(Instant::now());
    match drainer.rx.recv_timeout(wait) {
        Ok(res) => {
            let _ = drainer.handle.join();
            res.map_err(BridgeError::Io)
        }
        Err(RecvTimeoutError::Timeout) => Err(BridgeError::Automation(
            "pipe drain timed out waiting for child output EOF".to_string(),
        )),
        Err(RecvTimeoutError::Disconnected) => Err(BridgeError::Automation(
            "pipe reader thread panicked while draining child output".to_string(),
        )),
    }
}

#[cfg(unix)]
fn configure_process_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

#[cfg(unix)]
fn capture_pgid(child: &Child) -> Option<i32> {
    i32::try_from(child.id()).ok().filter(|&id| id > 0)
}

#[cfg(unix)]
fn kill_process_group(pgid: i32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGKILL: i32 = 9;
    // SAFETY: `pgid` was captured from a live child spawned with `process_group(0)`
    // before termination/wait, and `kill(-pgid, SIGKILL)` terminates that process group.
    let _ = unsafe { kill(-pgid, SIGKILL) };
}

#[cfg(unix)]
fn kill_process_tree(child: &mut Child, pgid: Option<i32>) {
    if let Some(pgid) = pgid {
        kill_process_group(pgid);
    }
    let _ = child.kill();
}

#[cfg(windows)]
mod win_job {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> *mut c_void;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn TerminateJobObject(h_job: *mut c_void, exit_code: u32) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub(super) struct JobGuard(*mut c_void);

    impl JobGuard {
        pub(super) fn assign(child: &Child) -> Option<Self> {
            // SAFETY: Null security attributes and unnamed job are valid inputs for `CreateJobObjectW`.
            let job = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
            if job.is_null() {
                return None;
            }
            let proc_handle = child.as_raw_handle();
            // SAFETY: `job` is a valid handle returned by `CreateJobObjectW` and `proc_handle` is
            // the live process handle owned by `child`.
            let ok = unsafe { AssignProcessToJobObject(job, proc_handle) };
            if ok == 0 {
                // SAFETY: `job` is a valid handle owned exclusively by this function.
                unsafe {
                    CloseHandle(job);
                }
                return None;
            }
            Some(Self(job))
        }

        pub(super) fn terminate(&self) {
            // SAFETY: `self.0` is a valid job object handle owned by `JobGuard`.
            let _ = unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid handle owned exclusively by `JobGuard`.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn kill_process_tree(child: &mut Child, job: Option<&win_job::JobGuard>) {
    if let Some(job_guard) = job {
        job_guard.terminate();
    } else {
        let mut tk = Command::new("taskkill");
        configure_subprocess_window(&mut tk);
        tk.args(["/F", "/T", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Ok(mut tk_child) = tk.spawn() {
            let _ = tk_child.wait();
        }
    }
    let _ = child.kill();
}

pub(crate) fn run_command_with_timeout(
    cmd: Command,
    timeout: Duration,
) -> Result<Output, BridgeError> {
    run_command_with_timeout_and_cap(cmd, timeout, MAX_PIPE_CAPTURE_BYTES)
}

pub(crate) fn run_command_with_timeout_and_cap(
    mut cmd: Command,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Output, BridgeError> {
    #[cfg(unix)]
    configure_process_group(&mut cmd);

    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    #[cfg(windows)]
    let job = win_job::JobGuard::assign(&child);
    #[cfg(unix)]
    let pgid = capture_pgid(&child);

    let stdout_drainer = spawn_pipe_drainer(child.stdout.take(), max_bytes);
    let stderr_drainer = spawn_pipe_drainer(child.stderr.take(), max_bytes);

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    #[cfg(windows)]
                    kill_process_tree(&mut child, job.as_ref());
                    #[cfg(unix)]
                    kill_process_tree(&mut child, pgid);
                    #[cfg(not(any(unix, windows)))]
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
                #[cfg(windows)]
                kill_process_tree(&mut child, job.as_ref());
                #[cfg(unix)]
                kill_process_tree(&mut child, pgid);
                #[cfg(not(any(unix, windows)))]
                let _ = child.kill();
                let _ = child.wait();
                break Err(BridgeError::Io(e));
            }
        }
    };

    match status {
        Ok(status) => {
            let drain_deadline = deadline.max(Instant::now() + Duration::from_millis(250));
            let map_drain_err = |err: BridgeError| {
                #[cfg(windows)]
                if let Some(ref job_guard) = job {
                    job_guard.terminate();
                }
                #[cfg(unix)]
                if let Some(pgid) = pgid {
                    kill_process_group(pgid);
                }
                match err {
                    BridgeError::Automation(ref m) if m.contains("pipe drain timed out") => {
                        BridgeError::Automation(format!(
                            "Word automation timed out after {}s while draining child output (dismiss any modal dialog in Microsoft Word)",
                            timeout.as_secs()
                        ))
                    }
                    other => other,
                }
            };
            let stdout =
                finish_pipe_drainer(stdout_drainer, drain_deadline).map_err(map_drain_err)?;
            let stderr =
                finish_pipe_drainer(stderr_drainer, drain_deadline).map_err(map_drain_err)?;
            Ok(Output {
                status,
                stdout,
                stderr,
            })
        }
        Err(err) => {
            // Brief grace window so reader threads finish cleanly when process-group/job kill
            // closed all pipe writers, without hanging if an escaped descendant kept a pipe open.
            let drain_deadline = Instant::now() + Duration::from_millis(100);
            let _ = finish_pipe_drainer(stdout_drainer, drain_deadline);
            let _ = finish_pipe_drainer(stderr_drainer, drain_deadline);
            Err(err)
        }
    }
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
                "invalid HTTP status from Zotero Connector on port {port}"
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

const PDF_RENDER_TIMEOUT: Duration = Duration::from_secs(60);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn configure_subprocess_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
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

pub(crate) fn strip_windows_verbatim_prefix(raw: &str) -> String {
    if raw
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\unc\"))
    {
        format!(r"\\{}", &raw[8..])
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        raw.to_string()
    }
}

pub(crate) fn normalize_external_tool_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if raw.starts_with(r"\\?\") {
        let stripped = strip_windows_verbatim_prefix(&raw);
        let stripped_path = PathBuf::from(&stripped);
        return fs::canonicalize(&stripped_path)
            .map(|p| PathBuf::from(strip_windows_verbatim_prefix(&p.to_string_lossy())))
            .unwrap_or(stripped_path);
    }
    let abs = fs::canonicalize(path).unwrap_or_else(|_| absolutize_path(path));
    PathBuf::from(strip_windows_verbatim_prefix(&abs.to_string_lossy()))
}

#[cfg(any(target_os = "windows", test))]
fn collect_windows_libreoffice_candidates(
    program_files: Option<&OsStr>,
    program_w6432: Option<&OsStr>,
    program_files_x86: Option<&OsStr>,
) -> Vec<PathBuf> {
    let mut candidates = vec![
        PathBuf::from("soffice.exe"),
        PathBuf::from("soffice"),
        PathBuf::from("libreoffice"),
    ];
    let mut push_unique = |candidate: PathBuf| {
        let norm = candidate.to_string_lossy();
        if !candidates
            .iter()
            .any(|existing| existing.to_string_lossy().eq_ignore_ascii_case(&norm))
        {
            candidates.push(candidate);
        }
    };
    for root in [program_files, program_w6432, program_files_x86]
        .into_iter()
        .flatten()
    {
        if !root.is_empty() {
            push_unique(
                PathBuf::from(root)
                    .join("LibreOffice")
                    .join("program")
                    .join("soffice.exe"),
            );
        }
    }
    push_unique(PathBuf::from(
        r"C:\Program Files\LibreOffice\program\soffice.exe",
    ));
    push_unique(PathBuf::from(
        r"C:\Program Files (x86)\LibreOffice\program\soffice.exe",
    ));
    candidates
}

fn libreoffice_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        collect_windows_libreoffice_candidates(
            std::env::var_os("ProgramFiles").as_deref(),
            std::env::var_os("ProgramW6432").as_deref(),
            std::env::var_os("ProgramFiles(x86)").as_deref(),
        )
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("soffice"),
            PathBuf::from("libreoffice"),
            PathBuf::from("/Applications/LibreOffice.app/Contents/MacOS/soffice"),
        ]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        vec![PathBuf::from("soffice"), PathBuf::from("libreoffice")]
    }
}

pub(crate) fn move_file_cross_fs(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    // Low-level move from a private TempDirGuard staging dir to the requested output path,
    // falling back to copy+remove across filesystems (never touches live user .docx targets).
    #[allow(clippy::disallowed_methods)]
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst)?;
            let _ = fs::remove_file(src);
            Ok(())
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) fn word_lock_file_names(file_name: &str) -> Vec<String> {
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let skip = match stem.chars().count() {
        0..=6 => 0,
        7 => 1,
        _ => 2,
    };
    let mut names = Vec::with_capacity(2);
    if skip > 0 {
        let tail: String = file_name.chars().skip(skip).collect();
        if !tail.is_empty() {
            names.push(format!("~${tail}"));
        }
    }
    let full = format!("~${file_name}");
    if !names.contains(&full) {
        names.push(full);
    }
    names
}

pub(crate) fn path_to_file_uri(path: &Path) -> String {
    let clean = strip_windows_verbatim_prefix(&path.to_string_lossy());
    let slash_path = clean.replace('\\', "/");
    let mut encoded = String::with_capacity(slash_path.len() + 16);
    for byte in slash_path.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                encoded.push(*byte as char)
            }
            b => {
                use std::fmt::Write as _;
                let _ = write!(&mut encoded, "%{b:02X}");
            }
        }
    }
    if let Some(unc_rest) = encoded.strip_prefix("//") {
        format!("file://{unc_rest}")
    } else if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

pub(crate) fn build_libreoffice_convert_command(
    bin: &Path,
    profile_dir: &Path,
    out_dir: &Path,
    input_path: &Path,
    convert_to: &str,
) -> Command {
    let mut cmd = Command::new(bin);
    configure_subprocess_window(&mut cmd);
    cmd.arg("--headless")
        .arg("--norestore")
        .arg(format!(
            "-env:UserInstallation={}",
            path_to_file_uri(profile_dir)
        ))
        .arg("--convert-to")
        .arg(convert_to)
        .arg("--outdir")
        .arg(out_dir)
        .arg(input_path);
    cmd
}

pub(crate) fn export_pdf_libreoffice(doc_path: &Path, out_pdf: &Path) -> Result<(), BridgeError> {
    if !doc_path.exists() {
        return Err(BridgeError::InvalidPath(doc_path.display().to_string()));
    }
    if let Some(parent) = out_pdf.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let clean_doc = normalize_external_tool_path(doc_path);
    let _guard = TempDirGuard::create_unique("wordx-lo")?;
    let tmp_dir = _guard.path().to_path_buf();
    let clean_tmp_dir = normalize_external_tool_path(&tmp_dir);
    let profile_dir = tmp_dir.join("lo-profile");
    fs::create_dir_all(&profile_dir)?;
    let clean_profile_dir = normalize_external_tool_path(&profile_dir);

    let candidates = libreoffice_candidates();
    let mut any_binary_found = false;
    let mut last_err: Option<String> = None;

    for bin in candidates {
        let cmd = build_libreoffice_convert_command(
            &bin,
            &clean_profile_dir,
            &clean_tmp_dir,
            &clean_doc,
            "pdf",
        );

        match run_command_with_timeout(cmd, PDF_RENDER_TIMEOUT) {
            Ok(out) => {
                any_binary_found = true;
                if out.status.success() {
                    let expected = clean_doc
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
                        let non_empty = fs::metadata(&pdf_src).is_ok_and(|m| m.len() > 0);
                        if !non_empty {
                            let _ = fs::remove_file(&pdf_src);
                            last_err = Some(format!(
                                "{} produced an empty PDF in {}",
                                bin.display(),
                                tmp_dir.display()
                            ));
                            continue;
                        }
                        move_file_cross_fs(&pdf_src, out_pdf)?;
                        if !fs::metadata(out_pdf).is_ok_and(|m| m.len() > 0) {
                            return Err(BridgeError::Automation(format!(
                                "LibreOffice produced an empty PDF at {}",
                                out_pdf.display()
                            )));
                        }
                        return Ok(());
                    }
                    last_err = Some(format!(
                        "{} exited cleanly but produced no PDF in {}",
                        bin.display(),
                        tmp_dir.display()
                    ));
                } else {
                    last_err = Some(format!(
                        "{} exited with status {}",
                        bin.display(),
                        out.status
                    ));
                }
            }
            Err(BridgeError::Io(e)) if e.kind() == ErrorKind::NotFound => continue,
            Err(BridgeError::Automation(msg)) => {
                any_binary_found = true;
                last_err = Some(format!("{} PDF conversion timed out: {msg}", bin.display()));
            }
            Err(e) => {
                last_err = Some(format!("failed to launch {}: {e}", bin.display()));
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

fn collect_sorted_non_empty_page_pngs(out_dir: &Path) -> Result<Vec<PathBuf>, BridgeError> {
    let pages = collect_sorted_page_pngs(out_dir)?;
    if pages.is_empty()
        || pages
            .iter()
            .any(|p| !fs::metadata(p).is_ok_and(|m| m.len() > 0))
    {
        return Ok(Vec::new());
    }
    Ok(pages)
}

fn clear_page_pngs(out_dir: &Path) {
    if let Ok(existing) = collect_sorted_page_pngs(out_dir) {
        for p in existing {
            let _ = fs::remove_file(p);
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) const WORD_FIND_MAX_CHARS: usize = 255;

#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) const WORD_FIND_TRUNCATE_CHARS: usize = 200;

#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) fn truncate_at_word_or_char_boundary(s: &str, max_units: usize) -> String {
    let mut utf16_count = 0usize;
    let mut cut_byte = 0usize;
    for (char_count, (idx, ch)) in s.char_indices().enumerate() {
        let next_utf16 = ch.len_utf16();
        if char_count >= max_units || utf16_count + next_utf16 > max_units {
            break;
        }
        utf16_count += next_utf16;
        cut_byte = idx + ch.len_utf8();
    }
    let prefix = &s[..cut_byte];
    if let Some(ws_idx) = prefix.rfind(|c: char| c.is_whitespace())
        && ws_idx >= cut_byte / 2
    {
        let candidate = prefix[..ws_idx].trim_end();
        if !candidate.is_empty() {
            return candidate.to_string();
        }
    }
    prefix.trim_end().to_string()
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) fn sanitize_locate_query(phrase: &str) -> String {
    let mut normalized = String::with_capacity(phrase.len());
    for ch in phrase.chars() {
        match ch {
            '\r' | '\n' | '\t' | '\u{000B}' | '\u{000C}' => {
                if !normalized.ends_with(' ') {
                    normalized.push(' ');
                }
            }
            c if c.is_control() => {}
            c => normalized.push(c),
        }
    }
    let trimmed = normalized.trim();
    if trimmed.chars().count() <= WORD_FIND_MAX_CHARS
        && trimmed.encode_utf16().count() <= WORD_FIND_MAX_CHARS
    {
        return trimmed.to_string();
    }
    truncate_at_word_or_char_boundary(trimmed, WORD_FIND_TRUNCATE_CHARS)
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn escape_ps_single(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        out.push(ch);
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(ch);
        }
    }
    out
}

#[cfg(any(target_os = "windows", test))]
fn build_winrt_pdf_render_script(clean_pdf_path: &str, clean_out_dir: &str, dpi: u32) -> String {
    format!(
        r#"$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Storage.StorageFile, Windows.Storage, ContentType = WindowsRuntime]
$null = [Windows.Data.Pdf.PdfDocument, Windows.Data.Pdf, ContentType = WindowsRuntime]
$null = [Windows.Data.Pdf.PdfPageRenderOptions, Windows.Data.Pdf, ContentType = WindowsRuntime]
$null = [Windows.Storage.Streams.InMemoryRandomAccessStream, Windows.Storage.Streams, ContentType = WindowsRuntime]
$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {{
    $_.Name -eq 'AsTask' -and
    $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
}})[0]
$asTaskAction = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {{
    $_.Name -eq 'AsTask' -and
    $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncAction'
}})[0]
function Await-WinRtOp($op, [Type]$resultType) {{
    $netTask = $asTaskGeneric.MakeGenericMethod($resultType).Invoke($null, @($op))
    $netTask.Wait(-1) | Out-Null
    $netTask.Result
}}
function Await-WinRtAction($action) {{
    $netTask = $asTaskAction.Invoke($null, @($action))
    $netTask.Wait(-1) | Out-Null
}}
$pdfPath = '{pdf_path}'
$outDir = '{out_dir}'
$dpi = {dpi}
$file = Await-WinRtOp ([Windows.Storage.StorageFile]::GetFileFromPathAsync($pdfPath)) ([Windows.Storage.StorageFile])
$pdfDoc = Await-WinRtOp ([Windows.Data.Pdf.PdfDocument]::LoadFromFileAsync($file)) ([Windows.Data.Pdf.PdfDocument])
try {{
    $count = [int]$pdfDoc.PageCount
    for ($i = 0; $i -lt $count; $i++) {{
        $page = $pdfDoc.GetPage([uint32]$i)
        $stream = New-Object Windows.Storage.Streams.InMemoryRandomAccessStream
        $netStream = $null
        $fs = $null
        try {{
            $opts = New-Object Windows.Data.Pdf.PdfPageRenderOptions
            $opts.DestinationWidth = [uint32][Math]::Max(1, [Math]::Round($page.Size.Width * $dpi / 96.0))
            $opts.DestinationHeight = [uint32][Math]::Max(1, [Math]::Round($page.Size.Height * $dpi / 96.0))
            Await-WinRtAction ($page.RenderToStreamAsync($stream, $opts))
            $stream.Seek(0)
            $netStream = [System.IO.WindowsRuntimeStreamExtensions]::AsStreamForRead($stream)
            $outPng = [System.IO.Path]::Combine($outDir, ('page-' + ($i + 1) + '.png'))
            $fs = [System.IO.File]::Create($outPng)
            $netStream.CopyTo($fs)
            $fs.Flush()
        }} finally {{
            if ($null -ne $fs) {{ $fs.Dispose() }}
            if ($null -ne $netStream) {{ $netStream.Dispose() }}
            if ($null -ne $stream) {{ $stream.Dispose() }}
            if ($null -ne $page) {{ $page.Dispose() }}
        }}
    }}
}} finally {{
    if ($pdfDoc -is [System.IDisposable]) {{ $pdfDoc.Dispose() }}
}}"#,
        pdf_path = escape_ps_single(clean_pdf_path),
        out_dir = escape_ps_single(clean_out_dir),
        dpi = dpi,
    )
}

#[cfg(target_os = "windows")]
fn render_pdf_pages_winrt(
    clean_pdf: &Path,
    clean_out_dir: &Path,
    out_dir: &Path,
    dpi: u32,
) -> Result<Vec<PathBuf>, BridgeError> {
    let pdf_str = clean_pdf.to_string_lossy();
    let out_str = clean_out_dir.to_string_lossy();
    let script = build_winrt_pdf_render_script(&pdf_str, &out_str, dpi);
    let mut cmd = Command::new("powershell");
    configure_subprocess_window(&mut cmd);
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    let out = run_command_with_timeout(cmd, PDF_RENDER_TIMEOUT)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(BridgeError::Automation(format!(
            "WinRT PdfDocument exited with status {}: {stderr}",
            out.status
        )));
    }
    let pages = collect_sorted_non_empty_page_pngs(out_dir)?;
    if pages.is_empty() {
        return Err(BridgeError::Automation(
            "WinRT PdfDocument exited cleanly but produced no non-empty page-*.png".to_string(),
        ));
    }
    Ok(pages)
}

#[cfg(target_os = "windows")]
fn render_pdf_pages_soffice_fallback(
    clean_pdf: &Path,
    out_dir: &Path,
) -> Result<Vec<PathBuf>, BridgeError> {
    let _guard = TempDirGuard::create_unique("wordx-pdf-png")?;
    let tmp_dir = _guard.path().to_path_buf();
    let clean_tmp_dir = normalize_external_tool_path(&tmp_dir);
    let profile_dir = tmp_dir.join("lo-profile");
    fs::create_dir_all(&profile_dir)?;
    let clean_profile_dir = normalize_external_tool_path(&profile_dir);

    let mut last_err: Option<String> = None;
    for bin in libreoffice_candidates() {
        let cmd = build_libreoffice_convert_command(
            &bin,
            &clean_profile_dir,
            &clean_tmp_dir,
            clean_pdf,
            "png",
        );

        match run_command_with_timeout(cmd, PDF_RENDER_TIMEOUT) {
            Ok(out) if out.status.success() => {
                let mut pngs: Vec<PathBuf> = fs::read_dir(&tmp_dir)?
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("png"))
                            && fs::metadata(p).is_ok_and(|m| m.len() > 0)
                    })
                    .collect();
                pngs.sort();
                if !pngs.is_empty() {
                    for (idx, src) in pngs.into_iter().enumerate() {
                        let dest = out_dir.join(format!("page-{}.png", idx + 1));
                        move_file_cross_fs(&src, &dest)?;
                    }
                    let pages = collect_sorted_non_empty_page_pngs(out_dir)?;
                    if !pages.is_empty() {
                        return Ok(pages);
                    }
                }
                last_err = Some(format!(
                    "{} exited cleanly but produced no non-empty PNG in {}",
                    bin.display(),
                    tmp_dir.display()
                ));
            }
            Ok(out) => {
                last_err = Some(format!(
                    "{} exited with status {}",
                    bin.display(),
                    out.status
                ));
            }
            Err(BridgeError::Io(e)) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                last_err = Some(format!("{} PNG conversion failed: {e}", bin.display()));
            }
        }
        if let Ok(rd) = fs::read_dir(&tmp_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_file() {
                    let _ = fs::remove_file(p);
                }
            }
        }
    }

    Err(BridgeError::Automation(last_err.unwrap_or_else(|| {
        "LibreOffice soffice PNG fallback unavailable".to_string()
    })))
}

/// Renders pages of `pdf_path` into PNG images inside `out_dir` at `dpi`.
/// Uses `pdftoppm -png -r <dpi>` first, falling back on Windows to WinRT
/// `Windows.Data.Pdf.PdfDocument` -> LibreOffice `soffice`, and on macOS to
/// `qlmanage -t` / `sips`.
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
    clear_page_pngs(out_dir);

    let clean_pdf = normalize_external_tool_path(pdf_path);
    let clean_out_dir = normalize_external_tool_path(out_dir);
    let mut errs: Vec<String> = Vec::new();

    let prefix = clean_out_dir.join("page");
    let dpi_str = dpi.to_string();
    let mut pdftoppm_cmd = Command::new("pdftoppm");
    configure_subprocess_window(&mut pdftoppm_cmd);
    pdftoppm_cmd
        .arg("-png")
        .arg("-r")
        .arg(&dpi_str)
        .arg(&clean_pdf)
        .arg(&prefix);

    match run_command_with_timeout(pdftoppm_cmd, PDF_RENDER_TIMEOUT) {
        Ok(out) if out.status.success() => {
            let pages = collect_sorted_non_empty_page_pngs(out_dir)?;
            if !pages.is_empty() {
                return Ok(pages);
            }
            errs.push("pdftoppm produced no non-empty page-*.png outputs".to_string());
        }
        Ok(out) => {
            errs.push(format!("pdftoppm exited with status {}", out.status));
        }
        Err(BridgeError::Io(e)) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => {
            errs.push(format!("pdftoppm failed: {e}"));
        }
    }
    clear_page_pngs(out_dir);

    #[cfg(target_os = "windows")]
    {
        match render_pdf_pages_winrt(&clean_pdf, &clean_out_dir, out_dir, dpi) {
            Ok(pages) => return Ok(pages),
            Err(e) => {
                errs.push(e.to_string());
            }
        }
        clear_page_pngs(out_dir);

        match render_pdf_pages_soffice_fallback(&clean_pdf, out_dir) {
            Ok(pages) => return Ok(pages),
            Err(e) => {
                errs.push(e.to_string());
            }
        }
        clear_page_pngs(out_dir);
    }

    #[cfg(target_os = "macos")]
    {
        let size_px = dpi.saturating_mul(11).max(512).to_string();
        let mut ql_cmd = Command::new("qlmanage");
        ql_cmd
            .args(["-t", "-s", &size_px, "-o"])
            .arg(&clean_out_dir)
            .arg(&clean_pdf);

        match run_command_with_timeout(ql_cmd, PDF_RENDER_TIMEOUT) {
            Ok(out) if out.status.success() => {
                if let Some(fname) = clean_pdf.file_name().and_then(|n| n.to_str()) {
                    let ql_out = out_dir.join(format!("{fname}.png"));
                    if ql_out.exists() && fs::metadata(&ql_out).is_ok_and(|m| m.len() > 0) {
                        let dest = out_dir.join("page-1.png");
                        move_file_cross_fs(&ql_out, &dest)?;
                        if fs::metadata(&dest).is_ok_and(|m| m.len() > 0) {
                            return Ok(vec![dest]);
                        }
                    }
                }
            }
            Ok(out) => {
                errs.push(format!("qlmanage exited with status {}", out.status));
            }
            Err(BridgeError::Io(e)) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                errs.push(format!("qlmanage failed: {e}"));
            }
        }

        let sips_dest = clean_out_dir.join("page-1.png");
        let mut sips_cmd = Command::new("sips");
        sips_cmd
            .args(["-s", "format", "png"])
            .arg(&clean_pdf)
            .arg("--out")
            .arg(&sips_dest);

        match run_command_with_timeout(sips_cmd, PDF_RENDER_TIMEOUT) {
            Ok(out) if out.status.success() => {
                let ret_dest = out_dir.join("page-1.png");
                if fs::metadata(&ret_dest).is_ok_and(|m| m.len() > 0) {
                    return Ok(vec![ret_dest]);
                }
            }
            Ok(out) => {
                errs.push(format!("sips exited with status {}", out.status));
            }
            Err(BridgeError::Io(e)) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                errs.push(format!("sips failed: {e}"));
            }
        }
    }

    let summary = if cfg!(target_os = "windows") {
        "no PDF page rasterizer available or conversion failed (tried pdftoppm / Windows.Data.Pdf.PdfDocument / soffice)"
    } else if cfg!(target_os = "macos") {
        "no PDF page rasterizer available or conversion failed (tried pdftoppm / macOS qlmanage / sips)"
    } else {
        "no PDF page rasterizer available or conversion failed (tried pdftoppm)"
    };
    let detail = if errs.is_empty() {
        String::new()
    } else {
        format!(": {}", errs.join("; "))
    };
    Err(BridgeError::Automation(format!("{summary}{detail}")))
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
        assert!(bridge.locate_phrases(sample, &[]).unwrap().is_empty());
        assert!(matches!(
            bridge.locate_phrases(sample, &["test", "other"]),
            Err(BridgeError::UnsupportedPlatform)
        ));
        assert!(matches!(
            bridge.sync_fields(sample),
            Err(BridgeError::NotAvailable(_))
        ));
    }

    #[test]
    fn sanitize_locate_query_normalizes_whitespace_and_enforces_word_find_limit() {
        assert_eq!(
            sanitize_locate_query("  alpha\r\nbeta\tgamma\n\rdelta  "),
            "alpha beta gamma delta"
        );
        assert_eq!(sanitize_locate_query(" \r\n\t "), "");

        // Queries <= 255 chars remain intact.
        let exact_255 = "a".repeat(255);
        assert_eq!(sanitize_locate_query(&exact_255), exact_255);

        // ASCII prose > 255 chars snaps cleanly to a word boundary <= 200 chars.
        let ascii_long = "word ".repeat(60); // 300 chars
        let ascii_sanitized = sanitize_locate_query(&ascii_long);
        assert!(ascii_sanitized.chars().count() <= WORD_FIND_TRUNCATE_CHARS);
        assert!(!ascii_sanitized.ends_with("wor"));
        assert!(ascii_sanitized.ends_with("word"));

        // CJK text > 255 chars truncates cleanly <= 200 chars without splitting UTF-8.
        let cjk_long = "气候变化影响".repeat(50); // 300 CJK chars (900 UTF-8 bytes)
        let cjk_sanitized = sanitize_locate_query(&cjk_long);
        assert_eq!(cjk_sanitized.chars().count(), WORD_FIND_TRUNCATE_CHARS);
        assert!(cjk_sanitized.is_char_boundary(cjk_sanitized.len()));

        // Astral UTF-16 surrogate pairs are bounded by UTF-16 code units as well.
        let emoji_long = "🌊".repeat(140); // 140 chars, 280 UTF-16 code units > 255
        let emoji_sanitized = sanitize_locate_query(&emoji_long);
        assert!(emoji_sanitized.encode_utf16().count() <= WORD_FIND_TRUNCATE_CHARS);

        // Mixed CJK punctuation, full-width symbols, and newlines preserve CJK characters intact.
        let cjk_mixed = "  第一段：全球变暖（2026年）\r\n对环流的影响；见图1。  ";
        assert_eq!(
            sanitize_locate_query(cjk_mixed),
            "第一段：全球变暖（2026年） 对环流的影响；见图1。"
        );
    }

    fn spawn_mock_zotero_once(response: Option<&'static [u8]>) -> (u16, thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 512];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req.extend_from_slice(&buf[..n]),
                }
            }
            if let Some(bytes) = response {
                let _ = stream.write_all(bytes);
                let _ = stream.flush();
            }
        });
        (port, handle)
    }

    #[test]
    fn probes_mock_and_closed_zotero_connector_ports() {
        let (live_port, live_handle) = spawn_mock_zotero_once(Some(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        ));
        probe_zotero_connector(live_port).unwrap();
        live_handle.join().unwrap();

        let (unavailable_port, unavailable_handle) = spawn_mock_zotero_once(Some(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ));
        assert!(matches!(
            probe_zotero_connector(unavailable_port),
            Err(BridgeError::NotAvailable(_))
        ));
        unavailable_handle.join().unwrap();

        let (eof_port, eof_handle) = spawn_mock_zotero_once(None);
        assert!(matches!(
            probe_zotero_connector(eof_port),
            Err(BridgeError::Automation(_))
        ));
        eof_handle.join().unwrap();

        // Port 0 is never bindable as a listener, avoiding ephemeral-port drop/rebind TOCTOU.
        assert!(matches!(
            probe_zotero_connector(0),
            Err(BridgeError::NotAvailable(_))
        ));

        let (banner_port, banner_handle) =
            spawn_mock_zotero_once(Some(b"SSH-2.0-LOCAL_SERVICE_BANNER_MARKER\r\n\r\n"));
        let banner_err = probe_zotero_connector(banner_port).unwrap_err();
        banner_handle.join().unwrap();
        assert!(matches!(banner_err, BridgeError::Automation(_)));
        let banner_msg = banner_err.to_string();
        assert!(
            !banner_msg.contains("LOCAL_SERVICE_BANNER_MARKER"),
            "probe_zotero_connector leaked raw banner: {banner_msg}"
        );
    }

    #[test]
    fn export_pdf_and_render_pages_validate_missing_inputs_and_zero_dpi() {
        let guard = TempDirGuard::create_unique("wordx-export-validate").unwrap();
        let bridge = select_bridge(false);
        let missing = guard.path().join("wordx_missing_doc.docx");
        let out_pdf = guard.path().join("wordx_unused_out.pdf");
        assert!(matches!(
            bridge.export_pdf(&missing, &out_pdf),
            Err(BridgeError::InvalidPath(_))
        ));

        let missing_pdf = guard.path().join("wordx_missing.pdf");
        let out_dir = guard.path().join("wordx_unused_pages");
        assert!(matches!(
            render_pdf_pages(&missing_pdf, &out_dir, 150),
            Err(BridgeError::InvalidPath(_))
        ));

        // Zero DPI check with an existing dummy file.
        let dummy = guard.path().join("wordx-dummy.pdf");
        fs::write(&dummy, b"%PDF-1.4\n%%EOF\n").unwrap();
        let err = render_pdf_pages(&dummy, &out_dir, 0);
        assert!(matches!(err, Err(BridgeError::Automation(_))));
    }

    #[test]
    fn sorts_rendered_page_filenames_numerically() {
        let guard = TempDirGuard::create_unique("wordx-sort-test").unwrap();
        for n in [10, 2, 1] {
            fs::write(guard.path().join(format!("page-{n}.png")), b"png").unwrap();
        }
        let sorted = collect_sorted_page_pngs(guard.path()).unwrap();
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
    fn run_command_with_timeout_kills_grandchild_holding_pipes() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 15 & sleep 15"]);
        let started = Instant::now();
        let err = run_command_with_timeout(cmd, Duration::from_millis(120)).unwrap_err();
        assert!(
            matches!(err, BridgeError::Automation(ref m) if m.contains("timed out")),
            "unexpected timeout error: {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout hung waiting for grandchild pipes: {:?}",
            started.elapsed()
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
        use std::os::windows::process::CommandExt;

        // Emit >64 KiB on both stdout and stderr via native cmd.exe `type` so an undrained pipe
        // would deadlock without paying PowerShell/.NET CLR cold-start latency under CI load.
        let guard = TempDirGuard::create_unique("wordx-pipe-drain").unwrap();
        let out_fixture = guard.path().join("stdout.bin");
        let err_fixture = guard.path().join("stderr.bin");
        fs::write(&out_fixture, vec![b'A'; 131_072]).unwrap();
        fs::write(&err_fixture, vec![b'B'; 131_072]).unwrap();

        let build_emit_cmd = || {
            let mut cmd = Command::new("cmd");
            cmd.env("WORDX_PIPE_OUT", &out_fixture)
                .env("WORDX_PIPE_ERR", &err_fixture)
                .arg("/D")
                .arg("/C")
                .raw_arg(r#"type "%WORDX_PIPE_OUT%" & type "%WORDX_PIPE_ERR%" 1>&2"#);
            cmd
        };

        let out = run_command_with_timeout(build_emit_cmd(), Duration::from_secs(15)).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 131_072);
        assert_eq!(out.stderr.len(), 131_072);
        assert!(out.stdout.iter().all(|&b| b == b'A'));
        assert!(out.stderr.iter().all(|&b| b == b'B'));

        // Verify per-stream cap continues draining to EOF without deadlock or memory spike.
        let capped =
            run_command_with_timeout_and_cap(build_emit_cmd(), Duration::from_secs(15), 4096)
                .unwrap();
        assert!(capped.status.success());
        assert_eq!(capped.stdout.len(), 4096);
        assert_eq!(capped.stderr.len(), 4096);

        // Verify timeout kills + reaps the process tree (cmd.exe + grandchild ping.exe) cleanly.
        let mut slow_cmd = Command::new("cmd");
        slow_cmd.args(["/D", "/C", "ping -n 11 127.0.0.1 >NUL"]);
        let started = Instant::now();
        let err = run_command_with_timeout(slow_cmd, Duration::from_millis(200)).unwrap_err();
        assert!(
            matches!(err, BridgeError::Automation(ref m) if m.contains("timed out")),
            "unexpected timeout error: {err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn strips_windows_verbatim_prefixes_for_drive_and_unc_paths() {
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\C:\docs\paper.pdf"),
            r"C:\docs\paper.pdf"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\UNC\fileserver\share\paper.pdf"),
            r"\\fileserver\share\paper.pdf"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\unc\fileserver\share\paper.pdf"),
            r"\\fileserver\share\paper.pdf"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"D:\work\out.pdf"),
            r"D:\work\out.pdf"
        );

        assert_eq!(
            normalize_external_tool_path(Path::new(r"\\?\C:\docs\paper.docx")),
            PathBuf::from(r"C:\docs\paper.docx")
        );
        assert_eq!(
            normalize_external_tool_path(Path::new(r"\\?\UNC\srv\share\paper.docx")),
            PathBuf::from(r"\\srv\share\paper.docx")
        );

        let guard = TempDirGuard::create_unique("wordx-norm-test").unwrap();
        let file = guard.path().join("sample.pdf");
        fs::write(&file, b"%PDF-1.4\n%%EOF\n").unwrap();
        let normalized = normalize_external_tool_path(&file);
        assert!(normalized.is_absolute());
        assert!(!normalized.to_string_lossy().starts_with(r"\\?\"));
    }

    #[test]
    fn winrt_pdf_script_builder_includes_cleanup_and_escapes_quotes() {
        let script = build_winrt_pdf_render_script(
            r"C:\docs\O'Brien\paper.pdf",
            r"C:\docs\O'Brien\pages",
            150,
        );
        assert!(script.contains("Add-Type -AssemblyName System.Runtime.WindowsRuntime"));
        assert!(script.contains("AsTask"));
        assert!(script.contains("AsStreamForRead"));
        assert!(script.contains("Windows.Storage.StorageFile"));
        assert!(script.contains("GetFileFromPathAsync"));
        assert!(script.contains("Windows.Data.Pdf.PdfDocument"));
        assert!(script.contains("RenderToStreamAsync"));
        assert!(script.contains("$fs.Dispose()"));
        assert!(script.contains("$netStream.Dispose()"));
        assert!(script.contains("$stream.Dispose()"));
        assert!(script.contains("$page.Dispose()"));
        assert!(script.contains("$pdfDoc.Dispose()"));
        assert!(script.contains(r"C:\docs\O''Brien\paper.pdf"));
        assert!(script.contains(r"C:\docs\O''Brien\pages"));
        assert!(script.contains("$dpi = 150"));
        assert!(!script.contains(r"\\?\"));
    }

    #[test]
    fn windows_libreoffice_candidates_prefer_soffice_exe_and_probe_program_files() {
        let candidates = collect_windows_libreoffice_candidates(
            Some(OsStr::new(r"D:\Program Files")),
            Some(OsStr::new(r"D:\Program Files")),
            Some(OsStr::new(r"D:\Program Files (x86)")),
        );
        assert_eq!(candidates[0], PathBuf::from("soffice.exe"));
        assert_eq!(candidates[1], PathBuf::from("soffice"));
        assert_eq!(candidates[2], PathBuf::from("libreoffice"));
        let expected_pf = PathBuf::from(r"D:\Program Files")
            .join("LibreOffice")
            .join("program")
            .join("soffice.exe");
        let expected_x86 = PathBuf::from(r"D:\Program Files (x86)")
            .join("LibreOffice")
            .join("program")
            .join("soffice.exe");
        assert!(candidates.contains(&expected_pf));
        assert!(candidates.contains(&expected_x86));
        assert!(candidates.contains(&PathBuf::from(
            r"C:\Program Files\LibreOffice\program\soffice.exe"
        )));
    }

    #[test]
    fn rejects_empty_page_png_outputs() {
        let guard = TempDirGuard::create_unique("wordx-empty-png-test").unwrap();
        fs::write(guard.path().join("page-1.png"), b"").unwrap();
        assert!(
            collect_sorted_non_empty_page_pngs(guard.path())
                .unwrap()
                .is_empty()
        );

        fs::write(guard.path().join("page-1.png"), b"pngdata").unwrap();
        assert_eq!(
            collect_sorted_non_empty_page_pngs(guard.path())
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn escapes_all_five_powershell_single_quote_delimiters() {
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
    }

    #[test]
    fn libreoffice_command_sets_isolated_user_installation_profile_uri() {
        assert_eq!(
            path_to_file_uri(Path::new("/tmp/wordx-lo/lo profile")),
            "file:///tmp/wordx-lo/lo%20profile"
        );
        assert_eq!(
            path_to_file_uri(Path::new(r"\\?\C:\Temp\lo#profile\sub")),
            "file:///C:/Temp/lo%23profile/sub"
        );
        assert_eq!(
            path_to_file_uri(Path::new(r"\\?\unc\server\share\lo-profile")),
            "file://server/share/lo-profile"
        );

        let cmd = build_libreoffice_convert_command(
            Path::new("soffice"),
            Path::new("/tmp/wordx-lo-123/lo-profile"),
            Path::new("/tmp/wordx-lo-123"),
            Path::new("/tmp/sample.docx"),
            "pdf",
        );
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                "--headless",
                "--norestore",
                "-env:UserInstallation=file:///tmp/wordx-lo-123/lo-profile",
                "--convert-to",
                "pdf",
                "--outdir",
                "/tmp/wordx-lo-123",
                "/tmp/sample.docx",
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_handles_detached_child_holding_pipes_past_deadline() {
        // Direct child exits immediately while leaving a grandchild holding stdout/stderr open.
        // Pipe draining must respect the timeout AND terminate the grandchild process group.
        let guard = TempDirGuard::create_unique("wordx-detached-child").unwrap();
        let pid_file = guard.path().join("grandchild.pid");
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            "sleep 15 & echo $! > \"$1\"; exit 0",
            "sh",
            &pid_file.to_string_lossy(),
        ]);
        let started = Instant::now();
        let err = run_command_with_timeout(cmd, Duration::from_millis(120)).unwrap_err();
        assert!(
            matches!(err, BridgeError::Automation(ref m) if m.contains("timed out")),
            "unexpected timeout error: {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "pipe drain hung waiting for background grandchild: {:?}",
            started.elapsed()
        );
        let grandchild_pid = fs::read_to_string(&pid_file).unwrap().trim().to_string();
        assert!(!grandchild_pid.is_empty());
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut still_alive = true;
        while Instant::now() < deadline {
            let alive = Command::new("kill")
                .args(["-0", &grandchild_pid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !alive {
                still_alive = false;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            !still_alive,
            "detached grandchild PID {grandchild_pid} survived pipe-drain timeout"
        );
    }
}
