use std::fs;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{PackageLimits, PkgError, PkgResult, validate_docx_reader};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Returns the single rolling session backup path (`<stem>.backup_session.docx`)
/// in the same directory as `dest`.
pub fn session_backup_path(dest: &Path) -> PathBuf {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let stem = dest
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("document");
    let ext = dest
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .unwrap_or("docx");
    parent.join(format!("{stem}.backup_session.{ext}"))
}

pub(crate) fn temp_path_for(dest: &Path) -> PathBuf {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("document.docx");
    let pid = std::process::id();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{file_name}.{pid}.{seq}.wordx.tmp"))
}

#[cfg(target_os = "macos")]
fn try_clonefile_cow(src: &Path, dst: &Path) -> bool {
    use std::ffi::{CString, c_char, c_int};
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn clonefile(src: *const c_char, dst: *const c_char, flags: u32) -> c_int;
    }

    let (Ok(src_c), Ok(dst_c)) = (
        CString::new(src.as_os_str().as_bytes()),
        CString::new(dst.as_os_str().as_bytes()),
    ) else {
        return false;
    };
    // SAFETY: `src_c` and `dst_c` are valid NUL-terminated C path strings.
    unsafe { clonefile(src_c.as_ptr(), dst_c.as_ptr(), 0) == 0 }
}

#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn try_ficlone_cow(src_f: &fs::File, dst_f: &fs::File) -> bool {
    use std::ffi::{c_int, c_ulong};
    use std::os::fd::AsRawFd;

    const FICLONE: c_ulong = 0x4004_9409;
    unsafe extern "C" {
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    }
    // SAFETY: Both file descriptors remain open for the duration of the call; `FICLONE`
    // clones extents via copy-on-write on Btrfs/XFS/bcachefs and fails cleanly without
    // modifying `dst_f` on unsupported filesystems (such as ext4).
    unsafe { ioctl(dst_f.as_raw_fd(), FICLONE, src_f.as_raw_fd()) == 0 }
}

/// Stages a copy of `src` into a same-directory temp file alongside `dst_for_tmp`
/// using APFS `clonefile` on macOS or Linux `ioctl(FICLONE)` reflink when available,
/// otherwise streaming through a 64 KiB buffer (`File::open` + `create_new` + `io::copy`
/// + `sync_all`) without copying Windows `FILE_ATTRIBUTE_READONLY` and with zero
/// full-file RAM buffering.
pub(crate) fn stage_file_copy_to_temp(src: &Path, dst_for_tmp: &Path) -> Result<PathBuf, PkgError> {
    if !fs::metadata(src)?.is_file() {
        return Err(PkgError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("source path is not a regular file: {}", src.display()),
        )));
    }
    let parent = dst_for_tmp
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = temp_path_for(dst_for_tmp);
    #[cfg(target_os = "macos")]
    if try_clonefile_cow(src, &tmp_path) {
        return Ok(tmp_path);
    }
    #[cfg(target_os = "macos")]
    if tmp_path.exists() {
        let _ = fs::remove_file(&tmp_path);
    }

    let res = (|| -> Result<(), PkgError> {
        let mut src_f = fs::File::open(src)?;
        let mut dst_f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        #[cfg(all(
            target_os = "linux",
            target_env = "gnu",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        let cloned = try_ficlone_cow(&src_f, &dst_f);
        #[cfg(not(all(
            target_os = "linux",
            target_env = "gnu",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )))]
        let cloned = false;
        if !cloned {
            std::io::copy(&mut src_f, &mut dst_f)?;
        }
        dst_f.sync_all()?;
        Ok(())
    })();

    if res.is_err() && tmp_path.exists() {
        let _ = fs::remove_file(&tmp_path);
    }
    res?;
    Ok(tmp_path)
}

/// Refreshes the single rolling session backup from `src` by staging a CoW or
/// streamed copy into a same-directory temp file and atomically replacing `*.backup_session.docx`.
pub fn refresh_session_backup(src: &Path) -> Result<PathBuf, PkgError> {
    let backup = session_backup_path(src);
    let tmp_path = stage_file_copy_to_temp(src, &backup)?;
    let rep = replace_file_cross_platform(&tmp_path, &backup);
    if rep.is_err() && tmp_path.exists() {
        let _ = fs::remove_file(&tmp_path);
    }
    rep?;
    Ok(backup)
}

/// Summary returned by [`restore_session_backup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreBackupReport {
    pub target: PathBuf,
    pub backup_path: PathBuf,
    pub dry_run: bool,
    pub backup_sha256: String,
    pub backup_bytes: u64,
    pub target_sha256_before: Option<String>,
    pub target_bytes_before: Option<u64>,
    pub target_sha256_after: Option<String>,
    pub target_bytes_after: Option<u64>,
}

fn inspect_target_state(target: &Path) -> PkgResult<(Option<String>, Option<u64>)> {
    if target.exists() {
        let sha = sha256_file_hex(target)?;
        let len = fs::metadata(target)?.len();
        Ok((Some(sha), Some(len)))
    } else {
        Ok((None, None))
    }
}

fn verify_expected_sha256(
    expected_sha256: Option<&str>,
    actual_sha256: Option<&str>,
) -> PkgResult<()> {
    if let Some(expected) = expected_sha256 {
        let expected_norm = expected.trim().to_ascii_lowercase();
        let actual = actual_sha256.unwrap_or("<missing>");
        if actual != expected_norm {
            return Err(PkgError::ConcurrentModification {
                expected: expected_norm,
                actual: actual.to_string(),
            });
        }
    }
    Ok(())
}

/// Restores `target` from its single rolling session backup (`<stem>.backup_session.docx`).
///
/// Validates that the backup exists and is a valid `.docx` archive within [`PackageLimits::default`],
/// optionally enforces `expected_sha256` against the current `target` on disk, and either reports
/// the validated state without writing (`dry_run = true`) or atomically replaces `target` via
/// [`write_bytes_atomic`] while leaving the session backup intact.
pub fn restore_session_backup(
    target: &Path,
    expected_sha256: Option<&str>,
    dry_run: bool,
) -> PkgResult<RestoreBackupReport> {
    let backup_path = session_backup_path(target);
    if !backup_path.exists() {
        return Err(PkgError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("session backup not found: {}", backup_path.display()),
        )));
    }
    if !backup_path.is_file() {
        return Err(PkgError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "session backup path is not a regular file: {}",
                backup_path.display()
            ),
        )));
    }

    let limits = PackageLimits::default();
    let backup_bytes = fs::metadata(&backup_path)?.len();
    let max_backup_bytes = crate::max_backup_archive_bytes(&limits);
    if backup_bytes > max_backup_bytes {
        return Err(PkgError::ZipBombLimitExceeded(format!(
            "session backup size {backup_bytes} bytes exceeds bounded restore limit {max_backup_bytes} bytes"
        )));
    }

    let mut backup_file = fs::File::open(&backup_path)?;
    validate_docx_reader(BufReader::new(&mut backup_file), &limits)?;
    backup_file.rewind()?;
    let backup_sha256 = sha256_reader_hex(&mut backup_file)?;
    drop(backup_file);

    let (target_sha256_before, target_bytes_before) = inspect_target_state(target)?;
    verify_expected_sha256(expected_sha256, target_sha256_before.as_deref())?;

    if dry_run {
        return Ok(RestoreBackupReport {
            target: target.to_path_buf(),
            backup_path,
            dry_run: true,
            backup_sha256,
            backup_bytes,
            target_sha256_before,
            target_bytes_before,
            target_sha256_after: None,
            target_bytes_after: None,
        });
    }

    let tmp_path = stage_file_copy_to_temp(&backup_path, target)?;
    let rep = replace_file_cross_platform(&tmp_path, target);
    if rep.is_err() && tmp_path.exists() {
        let _ = fs::remove_file(&tmp_path);
    }
    rep?;
    strip_quarantine(target);

    Ok(RestoreBackupReport {
        target: target.to_path_buf(),
        backup_path,
        dry_run: false,
        backup_sha256: backup_sha256.clone(),
        backup_bytes,
        target_sha256_before,
        target_bytes_before,
        target_sha256_after: Some(backup_sha256),
        target_bytes_after: Some(backup_bytes),
    })
}

/// Atomically writes `bytes` to `dest` via a same-directory temp file.
pub fn write_bytes_atomic(
    dest: &Path,
    bytes: &[u8],
    strip_quarantine_attr: bool,
) -> Result<(), PkgError> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = temp_path_for(dest);

    let write_res = (|| -> Result<(), PkgError> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        replace_file_cross_platform(&tmp_path, dest)?;
        Ok(())
    })();

    if write_res.is_err() && tmp_path.exists() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res?;

    if strip_quarantine_attr {
        strip_quarantine(dest);
    }

    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn replace_file_cross_platform(tmp: &Path, dest: &Path) -> Result<(), PkgError> {
    #[expect(
        clippy::disallowed_methods,
        reason = "same-directory atomic POSIX rename replacing dest after temp write + sync_all()"
    )]
    fs::rename(tmp, dest)?;
    Ok(())
}

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::fs;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;

    use crate::PkgError;

    const ERROR_INVALID_FUNCTION: i32 = 1;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PATH_NOT_FOUND: i32 = 3;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    const ERROR_NOT_SUPPORTED: i32 = 50;
    const ERROR_CALL_NOT_IMPLEMENTED: i32 = 120;
    const ERROR_UNABLE_TO_REMOVE_REPLACED: i32 = 1175;
    const ERROR_UNABLE_TO_MOVE_REPLACEMENT: i32 = 1176;
    const ERROR_UNABLE_TO_MOVE_REPLACEMENT_2: i32 = 1177;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReplaceFileW(
            replaced_file_name: *const u16,
            replacement_file_name: *const u16,
            backup_file_name: *const u16,
            replace_flags: u32,
            exclude: *mut c_void,
            reserved: *mut c_void,
        ) -> i32;

        fn MoveFileExW(
            existing_file_name: *const u16,
            new_file_name: *const u16,
            flags: u32,
        ) -> i32;
    }

    fn to_wide_null(path: &Path) -> Result<Vec<u16>, PkgError> {
        if path.as_os_str().is_empty() {
            return Err(PkgError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "empty Windows path",
            )));
        }
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(PkgError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Windows path contains interior NUL",
            )));
        }
        wide.push(0);
        Ok(wide)
    }

    fn is_lock_error_code(code: Option<i32>) -> bool {
        matches!(
            code,
            Some(ERROR_SHARING_VIOLATION) | Some(ERROR_LOCK_VIOLATION)
        )
    }

    fn confirm_dest_locked(dest: &Path) -> bool {
        match fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(dest)
        {
            Ok(_) => false,
            Err(err) => is_lock_error_code(err.raw_os_error()),
        }
    }

    fn move_file_replace(tmp_w: &[u16], dest_w: &[u16], dest: &Path) -> Result<(), PkgError> {
        // SAFETY: `tmp_w` and `dest_w` are valid NUL-terminated UTF-16 path buffers.
        let ok = unsafe {
            MoveFileExW(
                tmp_w.as_ptr(),
                dest_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if is_lock_error_code(err.raw_os_error()) {
            return Err(PkgError::FileLocked(dest.display().to_string()));
        }
        Err(PkgError::Io(err))
    }

    pub(super) fn replace_file_with_backup(
        tmp: &Path,
        dest: &Path,
        backup: Option<&Path>,
    ) -> Result<(), PkgError> {
        let tmp_w = to_wide_null(tmp)?;
        let dest_w = to_wide_null(dest)?;

        if !dest.exists() {
            return move_file_replace(&tmp_w, &dest_w, dest);
        }

        let backup_w = match backup {
            Some(backup_path) => {
                if let Some(parent) = backup_path.parent().filter(|p| !p.as_os_str().is_empty())
                    && !parent.exists()
                {
                    fs::create_dir_all(parent)?;
                }
                Some(to_wide_null(backup_path)?)
            }
            None => None,
        };
        let backup_ptr = backup_w.as_ref().map_or(std::ptr::null(), |w| w.as_ptr());

        // SAFETY: `dest_w`, `tmp_w`, and optional `backup_w` are valid NUL-terminated UTF-16 path buffers;
        // `exclude` and `reserved` pointers are null.
        let ok = unsafe {
            ReplaceFileW(
                dest_w.as_ptr(),
                tmp_w.as_ptr(),
                backup_ptr,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok != 0 {
            return Ok(());
        }

        let err = std::io::Error::last_os_error();
        let code = err.raw_os_error();
        match code {
            Some(ERROR_FILE_NOT_FOUND) | Some(ERROR_PATH_NOT_FOUND) => {
                return move_file_replace(&tmp_w, &dest_w, dest);
            }
            Some(c) if is_lock_error_code(Some(c)) => {
                return Err(PkgError::FileLocked(dest.display().to_string()));
            }
            Some(ERROR_UNABLE_TO_REMOVE_REPLACED) if confirm_dest_locked(dest) => {
                return Err(PkgError::FileLocked(dest.display().to_string()));
            }
            Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT) | Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2) => {
                return Err(PkgError::Io(err));
            }
            _ => {}
        }

        if let Some(backup_path) = backup {
            let dest_readonly = fs::metadata(dest).is_ok_and(|m| m.permissions().readonly());
            if dest_readonly {
                return Err(PkgError::Io(err));
            }
            // Stage the backup into a temp file BEFORE replacing `dest` so an existing
            // rollback snapshot is never clobbered if the retry replacement fails.
            let backup_tmp = super::stage_file_copy_to_temp(dest, backup_path)?;
            let retry_res = replace_file_with_backup(tmp, dest, None);
            if retry_res.is_err() {
                let _ = fs::remove_file(&backup_tmp);
                return retry_res;
            }
            let backup_rep = replace_file_with_backup(&backup_tmp, backup_path, None);
            if backup_rep.is_err() && backup_tmp.exists() {
                let _ = fs::remove_file(&backup_tmp);
            }
            return backup_rep;
        }

        if matches!(
            code,
            Some(ERROR_INVALID_FUNCTION)
                | Some(ERROR_NOT_SUPPORTED)
                | Some(ERROR_CALL_NOT_IMPLEMENTED)
        ) {
            let dest_readonly = fs::metadata(dest).is_ok_and(|m| m.permissions().readonly());
            if !dest_readonly && !confirm_dest_locked(dest) {
                return move_file_replace(&tmp_w, &dest_w, dest);
            }
        }

        Err(PkgError::Io(err))
    }
}

#[cfg(windows)]
pub(crate) fn replace_file_cross_platform(tmp: &Path, dest: &Path) -> Result<(), PkgError> {
    win32::replace_file_with_backup(tmp, dest, None)
}

#[cfg(windows)]
pub(crate) fn replace_file_with_optional_backup(
    tmp: &Path,
    dest: &Path,
    backup: Option<&Path>,
) -> Result<(), PkgError> {
    win32::replace_file_with_backup(tmp, dest, backup)
}

/// Clears macOS `com.apple.quarantine` extended attribute if present so Word
/// does not trigger sandbox recovery dialogs on rewritten documents.
pub fn strip_quarantine(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{CString, c_char, c_int};
        use std::os::unix::ffi::OsStrExt;

        unsafe extern "C" {
            fn removexattr(path: *const c_char, name: *const c_char, options: c_int) -> c_int;
        }

        let Ok(path_c) = CString::new(path.as_os_str().as_bytes()) else {
            return;
        };
        // SAFETY: `path_c` and the C literal are valid NUL-terminated C strings; `removexattr` ignores missing attributes.
        let _ = unsafe { removexattr(path_c.as_ptr(), c"com.apple.quarantine".as_ptr(), 0) };
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
    }
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

#[derive(Clone, Copy)]
enum Sha256Backend {
    #[cfg(target_arch = "aarch64")]
    Aarch64Sha2,
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    X86Sha,
    Scalar,
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "sha2")]
unsafe fn compress_blocks_aarch64(state: &mut [u32; 8], blocks: &[u8]) {
    #[cfg(target_endian = "little")]
    use std::arch::aarch64::vrev32q_u8;
    use std::arch::aarch64::{
        vaddq_u32, vld1q_u8, vld1q_u32, vreinterpretq_u32_u8, vsha256h2q_u32, vsha256hq_u32,
        vsha256su0q_u32, vsha256su1q_u32, vst1q_u32,
    };

    if blocks.len() < 64 {
        return;
    }

    // SAFETY: `sha2` target feature is enabled; `state` is `[u32; 8]` (4-byte aligned),
    // `SHA256_K` is `[u32; 64]` (4-byte aligned), and each `block` from `as_chunks::<64>().0`
    // is a `&[u8; 64]` providing 64 readable bytes.
    unsafe {
        let mut abcd = vld1q_u32(state.as_ptr());
        let mut efgh = vld1q_u32(state.as_ptr().add(4));

        macro_rules! load_be {
            ($ptr:expr) => {{
                let raw = vld1q_u8($ptr);
                #[cfg(target_endian = "little")]
                {
                    vreinterpretq_u32_u8(vrev32q_u8(raw))
                }
                #[cfg(target_endian = "big")]
                {
                    vreinterpretq_u32_u8(raw)
                }
            }};
        }

        macro_rules! rounds4 {
            ($w:expr, $k_idx:expr) => {{
                let k = vld1q_u32(SHA256_K.as_ptr().add($k_idx));
                let wk = vaddq_u32($w, k);
                let abcd_prev = abcd;
                abcd = vsha256hq_u32(abcd_prev, efgh, wk);
                efgh = vsha256h2q_u32(efgh, abcd_prev, wk);
            }};
        }

        macro_rules! step4 {
            ($w0:expr, $w1:expr, $w2:expr, $w3:expr, $k_idx:expr) => {{
                rounds4!($w0, $k_idx);
                $w0 = vsha256su1q_u32(vsha256su0q_u32($w0, $w1), $w2, $w3);
            }};
        }

        for block in blocks.as_chunks::<64>().0 {
            let abcd_save = abcd;
            let efgh_save = efgh;

            let ptr = block.as_ptr();
            let mut w0 = load_be!(ptr);
            let mut w1 = load_be!(ptr.add(16));
            let mut w2 = load_be!(ptr.add(32));
            let mut w3 = load_be!(ptr.add(48));

            for base in [0usize, 16, 32] {
                step4!(w0, w1, w2, w3, base);
                step4!(w1, w2, w3, w0, base + 4);
                step4!(w2, w3, w0, w1, base + 8);
                step4!(w3, w0, w1, w2, base + 12);
            }
            rounds4!(w0, 48);
            rounds4!(w1, 52);
            rounds4!(w2, 56);
            rounds4!(w3, 60);

            abcd = vaddq_u32(abcd, abcd_save);
            efgh = vaddq_u32(efgh, efgh_save);
        }

        vst1q_u32(state.as_mut_ptr(), abcd);
        vst1q_u32(state.as_mut_ptr().add(4), efgh);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "sha,sse4.1,ssse3")]
unsafe fn compress_blocks_x86_sha(state: &mut [u32; 8], blocks: &[u8]) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::{
        __m128i, _mm_add_epi32, _mm_alignr_epi8, _mm_loadu_si128, _mm_set_epi8,
        _mm_sha256msg1_epu32, _mm_sha256msg2_epu32, _mm_sha256rnds2_epu32, _mm_shuffle_epi8,
        _mm_shuffle_epi32, _mm_storeu_si128, _mm_unpackhi_epi64, _mm_unpacklo_epi64,
    };
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::{
        __m128i, _mm_add_epi32, _mm_alignr_epi8, _mm_loadu_si128, _mm_set_epi8,
        _mm_sha256msg1_epu32, _mm_sha256msg2_epu32, _mm_sha256rnds2_epu32, _mm_shuffle_epi8,
        _mm_shuffle_epi32, _mm_storeu_si128, _mm_unpackhi_epi64, _mm_unpacklo_epi64,
    };

    if blocks.len() < 64 {
        return;
    }

    // SAFETY: `sha`, `sse4.1`, and `ssse3` target features are enabled; `_mm_loadu_si128`
    // and `_mm_storeu_si128` accept unaligned pointers, `state` is `[u32; 8]`, `SHA256_K`
    // is `[u32; 64]`, and each `block` from `as_chunks::<64>().0` is a `&[u8; 64]` providing
    // 64 readable bytes.
    unsafe {
        // Pack [A, B, C, D] and [E, F, G, H] into SHA-NI lane layout:
        // abef = [F, E, B, A] and cdgh = [H, G, D, C].
        let abcd_in = _mm_loadu_si128(state.as_ptr().cast::<__m128i>());
        let efgh_in = _mm_loadu_si128(state.as_ptr().add(4).cast::<__m128i>());
        let abcd_rev = _mm_shuffle_epi32(abcd_in, 0x1B);
        let efgh_rev = _mm_shuffle_epi32(efgh_in, 0x1B);
        let mut abef = _mm_unpackhi_epi64(efgh_rev, abcd_rev);
        let mut cdgh = _mm_unpacklo_epi64(efgh_rev, abcd_rev);

        let bswap = _mm_set_epi8(12, 13, 14, 15, 8, 9, 10, 11, 4, 5, 6, 7, 0, 1, 2, 3);

        macro_rules! rounds4 {
            ($w:expr, $k_idx:expr) => {{
                let k = _mm_loadu_si128(SHA256_K.as_ptr().add($k_idx).cast::<__m128i>());
                let wk = _mm_add_epi32($w, k);
                cdgh = _mm_sha256rnds2_epu32(cdgh, abef, wk);
                abef = _mm_sha256rnds2_epu32(abef, cdgh, _mm_shuffle_epi32(wk, 0x0E));
            }};
        }

        macro_rules! step4 {
            ($w0:expr, $w1:expr, $w2:expr, $w3:expr, $k_idx:expr) => {{
                rounds4!($w0, $k_idx);
                let tmp =
                    _mm_add_epi32(_mm_sha256msg1_epu32($w0, $w1), _mm_alignr_epi8($w3, $w2, 4));
                $w0 = _mm_sha256msg2_epu32(tmp, $w3);
            }};
        }

        for block in blocks.as_chunks::<64>().0 {
            let abef_save = abef;
            let cdgh_save = cdgh;

            let ptr = block.as_ptr();
            let mut w0 = _mm_shuffle_epi8(_mm_loadu_si128(ptr.cast::<__m128i>()), bswap);
            let mut w1 = _mm_shuffle_epi8(_mm_loadu_si128(ptr.add(16).cast::<__m128i>()), bswap);
            let mut w2 = _mm_shuffle_epi8(_mm_loadu_si128(ptr.add(32).cast::<__m128i>()), bswap);
            let mut w3 = _mm_shuffle_epi8(_mm_loadu_si128(ptr.add(48).cast::<__m128i>()), bswap);

            for base in [0usize, 16, 32] {
                step4!(w0, w1, w2, w3, base);
                step4!(w1, w2, w3, w0, base + 4);
                step4!(w2, w3, w0, w1, base + 8);
                step4!(w3, w0, w1, w2, base + 12);
            }
            rounds4!(w0, 48);
            rounds4!(w1, 52);
            rounds4!(w2, 56);
            rounds4!(w3, 60);

            abef = _mm_add_epi32(abef, abef_save);
            cdgh = _mm_add_epi32(cdgh, cdgh_save);
        }

        let abcd_out = _mm_shuffle_epi32(_mm_unpackhi_epi64(cdgh, abef), 0x1B);
        let efgh_out = _mm_shuffle_epi32(_mm_unpacklo_epi64(cdgh, abef), 0x1B);
        _mm_storeu_si128(state.as_mut_ptr().cast::<__m128i>(), abcd_out);
        _mm_storeu_si128(state.as_mut_ptr().add(4).cast::<__m128i>(), efgh_out);
    }
}

fn compress_blocks_scalar(state: &mut [u32; 8], blocks: &[u8]) {
    for block in blocks.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(hh);
    }
}

fn compress_blocks_with(backend: Sha256Backend, state: &mut [u32; 8], blocks: &[u8]) {
    if blocks.len() < 64 {
        return;
    }
    match backend {
        #[cfg(target_arch = "aarch64")]
        Sha256Backend::Aarch64Sha2 => {
            // SAFETY: `Sha256::new` detected the `sha2` target feature on this aarch64 CPU.
            unsafe { compress_blocks_aarch64(state, blocks) }
        }
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        Sha256Backend::X86Sha => {
            // SAFETY: `Sha256::new` detected `sha`, `sse4.1`, and `ssse3` on this x86/x86_64 CPU.
            unsafe { compress_blocks_x86_sha(state, blocks) }
        }
        Sha256Backend::Scalar => compress_blocks_scalar(state, blocks),
    }
}

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
    backend: Sha256Backend,
}

impl Sha256 {
    fn new() -> Self {
        #[cfg(target_arch = "aarch64")]
        let backend = if std::arch::is_aarch64_feature_detected!("sha2") {
            Sha256Backend::Aarch64Sha2
        } else {
            Sha256Backend::Scalar
        };
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        let backend = if std::arch::is_x86_feature_detected!("sha")
            && std::arch::is_x86_feature_detected!("sse4.1")
            && std::arch::is_x86_feature_detected!("ssse3")
        {
            Sha256Backend::X86Sha
        } else {
            Sha256Backend::Scalar
        };
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86", target_arch = "x86_64")))]
        let backend = Sha256Backend::Scalar;

        Self::with_backend(backend)
    }

    fn with_backend(backend: Sha256Backend) -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
            backend,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);

        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                compress_blocks_with(self.backend, &mut self.state, &self.buf);
                self.buf_len = 0;
            }
        }

        let aligned_len = (data.len() / 64) * 64;
        if aligned_len > 0 {
            compress_blocks_with(self.backend, &mut self.state, &data[..aligned_len]);
        }

        let rem = &data[aligned_len..];
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let mut tail = [0u8; 128];
        tail[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
        tail[self.buf_len] = 0x80;

        let pad_len = if self.buf_len + 1 + 8 <= 64 { 64 } else { 128 };
        let bit_len = self.total_bytes.wrapping_mul(8);
        tail[pad_len - 8..pad_len].copy_from_slice(&bit_len.to_be_bytes());

        compress_blocks_with(self.backend, &mut self.state, &tail[..pad_len]);

        let mut out = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write;
            let _ = write!(&mut out, "{word:08x}");
        }
        out
    }
}

/// Computes the lowercase hexadecimal SHA-256 digest of `bytes` in pure Rust
/// without external dependencies (FIPS 180-4) using zero heap allocations for input blocks.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize_hex()
}

/// Streams any `Read` source through a fixed 256 KiB buffer to compute its
/// lowercase hexadecimal SHA-256 digest in `O(1)` memory.
pub(crate) fn sha256_reader_hex<R: Read>(reader: &mut R) -> Result<String, PkgError> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        };
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

/// Streams a file through a fixed 256 KiB buffer to compute its lowercase
/// hexadecimal SHA-256 digest without loading the file into memory.
pub fn sha256_file_hex(path: &Path) -> Result<String, PkgError> {
    let mut file = fs::File::open(path)?;
    sha256_reader_hex(&mut file)
}

/// Seek-aware [`Write`] wrapper that incrementally hashes sequential output bytes
/// in `O(1)` memory. If the caller seeks away from the current high-water mark
/// (such as a backward seek to patch a ZIP local file header or a forward sparse gap),
/// the streaming digest is invalidated so the caller falls back to `rewind` +
/// [`sha256_reader_hex`].
pub(crate) struct HashingWriter<W> {
    inner: W,
    hasher: Sha256,
    pos: u64,
    high_water: u64,
    valid: bool,
}

impl<W> HashingWriter<W> {
    pub(crate) fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            pos: 0,
            high_water: 0,
            valid: true,
        }
    }

    pub(crate) fn into_inner_and_digest(self) -> (W, Option<String>) {
        let digest = self.valid.then(|| self.hasher.finalize_hex());
        (self.inner, digest)
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        if self.valid {
            if self.pos == self.high_water {
                self.hasher.update(&buf[..n]);
            } else {
                self.valid = false;
            }
        }
        self.pos = self.pos.saturating_add(n as u64);
        if self.pos > self.high_water {
            self.high_water = self.pos;
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Seek> Seek for HashingWriter<W> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let new_pos = self.inner.seek(pos)?;
        if new_pos != self.high_water {
            self.valid = false;
        }
        self.pos = new_pos;
        Ok(new_pos)
    }
}

#[cfg(test)]
pub(crate) struct TempDirGuard(PathBuf);

#[cfg(test)]
impl TempDirGuard {
    pub(crate) fn create_unique(prefix: &str) -> Self {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("{prefix}_{}_{nanos}_{seq}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempDirGuard {
    #[expect(
        clippy::disallowed_methods,
        reason = "test fixture directory cleanup on drop"
    )]
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PkgError, refresh_session_backup, restore_session_backup, session_backup_path,
        sha256_file_hex, sha256_hex, temp_path_for, write_bytes_atomic,
    };
    use std::collections::HashSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestDirGuard {
        path: PathBuf,
    }

    impl TestDirGuard {
        #[expect(
            clippy::disallowed_methods,
            reason = "test fixture directory reset before creation"
        )]
        fn new(label: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "wordx_atomic_{label}_{}_{}",
                std::process::id(),
                seq
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestDirGuard {
        #[expect(
            clippy::disallowed_methods,
            reason = "test fixture directory cleanup on drop"
        )]
        fn drop(&mut self) {
            if let Ok(entries) = fs::read_dir(&self.path) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if let Ok(meta) = fs::metadata(&p) {
                        let mut perms = meta.permissions();
                        if perms.readonly() {
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                perms.set_mode(0o644);
                            }
                            #[cfg(not(unix))]
                            #[expect(
                                clippy::permissions_set_readonly_false,
                                reason = "clear Windows readonly bit in test fixture cleanup"
                            )]
                            perms.set_readonly(false);
                            let _ = fs::set_permissions(&p, perms);
                        }
                    }
                }
            }
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn count_tmp_files(dir: &Path) -> usize {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.ends_with(".wordx.tmp"))
            })
            .count()
    }

    #[test]
    fn matches_nist_sha256_vectors_and_streaming_boundaries() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Exercise 55/56/64/128-byte padding boundaries and multi-chunk streaming.
        let p55 = vec![b'a'; 55];
        let p56 = vec![b'a'; 56];
        let p64 = vec![b'b'; 64];
        let p130k = vec![0x5Au8; 130 * 1024 + 17];
        assert_eq!(
            sha256_hex(&p55),
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
        );
        assert_eq!(
            sha256_hex(&p56),
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
        );
        assert_eq!(
            sha256_hex(&p64),
            "a0fab1377f49a759b57f63318262ebe89fabfc990e8e93ceac2984561482b9d4"
        );

        let mut chunked = super::Sha256::new();
        chunked.update(&p130k[..13]);
        chunked.update(&p130k[13..77]);
        chunked.update(&p130k[77..65536]);
        chunked.update(&p130k[65536..]);
        assert_eq!(chunked.finalize_hex(), sha256_hex(&p130k));

        let _tmp_guard = super::TempDirGuard::create_unique("wordx_sha_stream");
        let tmp = _tmp_guard.path().join("payload.bin");
        fs::write(&tmp, &p130k).unwrap();
        assert_eq!(sha256_file_hex(&tmp).unwrap(), sha256_hex(&p130k));
    }

    fn sha256_scalar_hex(bytes: &[u8]) -> String {
        let mut hasher = super::Sha256::with_backend(super::Sha256Backend::Scalar);
        hasher.update(bytes);
        hasher.finalize_hex()
    }

    struct SmallChunkReader<'a> {
        data: &'a [u8],
        pos: usize,
        chunk_size: usize,
    }

    impl std::io::Read for SmallChunkReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let take = buf
                .len()
                .min(self.chunk_size)
                .min(self.data.len() - self.pos);
            buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
            self.pos += take;
            Ok(take)
        }
    }

    #[test]
    fn hardware_sha256_matches_scalar_parity_across_nist_boundaries_and_2mib_stream() {
        let nist_vectors: &[(&[u8], &str)] = &[
            (
                b"",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
            (
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
                "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
            ),
        ];

        for &(input, expected) in nist_vectors {
            assert_eq!(sha256_scalar_hex(input), expected);
            assert_eq!(sha256_hex(input), expected);
            let mut cursor = std::io::Cursor::new(input);
            assert_eq!(super::sha256_reader_hex(&mut cursor).unwrap(), expected);
        }

        // Exact block & padding boundary lengths.
        for len in [0usize, 1, 55, 56, 63, 64, 65, 127, 128, 129] {
            let buf: Vec<u8> = (0..len)
                .map(|i| ((i.wrapping_mul(131)).wrapping_add(17) & 0xff) as u8)
                .collect();
            let scalar = sha256_scalar_hex(&buf);
            assert_eq!(sha256_hex(&buf), scalar, "mismatch at boundary len={len}");
            let mut small = SmallChunkReader {
                data: &buf,
                pos: 0,
                chunk_size: 7,
            };
            assert_eq!(
                super::sha256_reader_hex(&mut small).unwrap(),
                scalar,
                "reader mismatch at boundary len={len}"
            );
        }

        // 2 MiB pseudo-random byte slice covering multi-block SIMD loops and 256 KiB reader chunks.
        let mut payload = vec![0u8; 2 * 1024 * 1024 + 37];
        let mut rng: u64 = 0x9e37_79b9_7f4a_7c15;
        for byte in &mut payload {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            *byte = (rng >> 24) as u8;
        }
        let expected_scalar = sha256_scalar_hex(&payload);
        assert_eq!(sha256_hex(&payload), expected_scalar);

        let mut full_cursor = std::io::Cursor::new(&payload);
        assert_eq!(
            super::sha256_reader_hex(&mut full_cursor).unwrap(),
            expected_scalar
        );

        let mut small_reader = SmallChunkReader {
            data: &payload,
            pos: 0,
            chunk_size: 37,
        };
        assert_eq!(
            super::sha256_reader_hex(&mut small_reader).unwrap(),
            expected_scalar
        );
    }

    #[test]
    fn concurrent_temp_path_for_produces_distinct_paths() {
        let dir = TestDirGuard::new("concurrent_tmp");
        let dest = dir.path().join("paper.docx");
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let target = dest.clone();
                std::thread::spawn(move || {
                    (0..100).map(|_| temp_path_for(&target)).collect::<Vec<_>>()
                })
            })
            .collect();

        let pid_marker = format!(".{}.", std::process::id());
        let mut unique = HashSet::new();
        for handle in handles {
            for path in handle.join().unwrap() {
                let name = path.file_name().unwrap().to_str().unwrap();
                assert!(name.starts_with(".paper.docx."));
                assert!(name.contains(&pid_marker));
                assert!(name.ends_with(".wordx.tmp"));
                assert!(unique.insert(path));
            }
        }
        assert_eq!(unique.len(), 800);
    }

    #[test]
    fn write_bytes_atomic_creates_and_replaces_existing_file() {
        let dir = TestDirGuard::new("create_replace");
        let dest = dir.path().join("doc.docx");

        write_bytes_atomic(&dest, b"first-version", false).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"first-version");
        assert_eq!(count_tmp_files(dir.path()), 0);

        write_bytes_atomic(&dest, b"second-version", false).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"second-version");
        assert_eq!(count_tmp_files(dir.path()), 0);
    }

    #[test]
    fn write_bytes_atomic_preserves_dest_when_target_is_directory() {
        let dir = TestDirGuard::new("dir_blocked");
        let dest = dir.path().join("protected.docx");
        fs::create_dir(&dest).unwrap();
        let sentinel = dest.join("keep.txt");
        fs::write(&sentinel, b"intact").unwrap();

        let res = write_bytes_atomic(&dest, b"replacement", false);
        assert!(res.is_err());
        assert!(dest.is_dir());
        assert_eq!(fs::read(&sentinel).unwrap(), b"intact");
        assert_eq!(count_tmp_files(dir.path()), 0);
    }

    #[cfg(windows)]
    #[test]
    fn write_bytes_atomic_locked_dest_returns_file_locked_and_preserves_dest() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = TestDirGuard::new("win_locked");
        let dest = dir.path().join("locked.docx");
        write_bytes_atomic(&dest, b"original-locked", false).unwrap();

        let lock_guard = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&dest)
            .unwrap();

        let res = write_bytes_atomic(&dest, b"new-payload", false);
        assert!(
            matches!(res, Err(PkgError::FileLocked(_))),
            "expected FileLocked, got {res:?}"
        );
        drop(lock_guard);

        assert_eq!(fs::read(&dest).unwrap(), b"original-locked");
        assert_eq!(count_tmp_files(dir.path()), 0);
    }

    #[cfg(windows)]
    #[test]
    fn write_bytes_atomic_no_delete_share_returns_file_locked_and_preserves_dest() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = TestDirGuard::new("win_no_delete_share");
        let dest = dir.path().join("shared_no_del.docx");
        write_bytes_atomic(&dest, b"original-no-delete", false).unwrap();

        // FILE_SHARE_READ | FILE_SHARE_WRITE without FILE_SHARE_DELETE triggers
        // ERROR_UNABLE_TO_REMOVE_REPLACED (1175) in ReplaceFileW.
        let lock_guard = fs::OpenOptions::new()
            .read(true)
            .share_mode(1 | 2)
            .open(&dest)
            .unwrap();

        let res = write_bytes_atomic(&dest, b"new-payload", false);
        assert!(
            matches!(res, Err(PkgError::FileLocked(_))),
            "expected FileLocked, got {res:?}"
        );
        drop(lock_guard);

        assert_eq!(fs::read(&dest).unwrap(), b"original-no-delete");
        assert_eq!(count_tmp_files(dir.path()), 0);
    }

    #[cfg(windows)]
    #[test]
    fn write_bytes_atomic_readonly_dest_fails_and_preserves_dest() {
        let dir = TestDirGuard::new("win_readonly");
        let dest = dir.path().join("readonly.docx");
        write_bytes_atomic(&dest, b"original-readonly", false).unwrap();

        let mut perms = fs::metadata(&dest).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&dest, perms).unwrap();

        let res = write_bytes_atomic(&dest, b"new-payload", false);
        assert!(
            matches!(res, Err(PkgError::Io(_))),
            "expected Io error on read-only target, got {res:?}"
        );
        assert_eq!(fs::read(&dest).unwrap(), b"original-readonly");
        assert_eq!(count_tmp_files(dir.path()), 0);
    }

    #[test]
    fn refresh_session_backup_preserves_bytes_isolates_cow_and_overwrites_cleanly() {
        let dir = TestDirGuard::new("session_backup_cow");
        let src = dir.path().join("paper.docx");
        let payload_v1 = vec![0x4Au8; 256 * 1024 + 19];
        fs::write(&src, &payload_v1).unwrap();

        let backup = super::refresh_session_backup(&src).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), payload_v1);
        assert_eq!(count_tmp_files(dir.path()), 0);

        // Mutating `src` after creating the backup must never affect the backup (CoW isolation).
        let payload_v2 = vec![0x7Bu8; 128 * 1024 + 7];
        fs::write(&src, &payload_v2).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), payload_v1);

        let backup2 = super::refresh_session_backup(&src).unwrap();
        assert_eq!(backup2, backup);
        assert_eq!(fs::read(&backup).unwrap(), payload_v2);
        assert_eq!(count_tmp_files(dir.path()), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn strip_quarantine_removes_quarantine_xattr_and_noops_when_absent() {
        use std::ffi::{CString, c_char, c_int, c_void};
        use std::os::unix::ffi::OsStrExt;

        unsafe extern "C" {
            fn setxattr(
                path: *const c_char,
                name: *const c_char,
                value: *const c_void,
                size: usize,
                position: u32,
                options: c_int,
            ) -> c_int;
            fn getxattr(
                path: *const c_char,
                name: *const c_char,
                value: *mut c_void,
                size: usize,
                position: u32,
                options: c_int,
            ) -> isize;
        }

        let dir = TestDirGuard::new("macos_xattr");
        let target = dir.path().join("quarantined.docx");
        fs::write(&target, b"docx").unwrap();
        let target_c = CString::new(target.as_os_str().as_bytes()).unwrap();
        let val = b"0081;00000000;Safari;";
        // SAFETY: `target_c`, `c"com.apple.quarantine"`, and `val` are valid pointers with matching byte length.
        let rc = unsafe {
            setxattr(
                target_c.as_ptr(),
                c"com.apple.quarantine".as_ptr(),
                val.as_ptr().cast::<c_void>(),
                val.len(),
                0,
                0,
            )
        };
        assert_eq!(rc, 0);
        // SAFETY: `target_c` and `c"com.apple.quarantine"` are valid NUL-terminated C strings; null buffer queries length.
        let len_before = unsafe {
            getxattr(
                target_c.as_ptr(),
                c"com.apple.quarantine".as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                0,
            )
        };
        assert!(len_before > 0);

        super::strip_quarantine(&target);
        // SAFETY: `target_c` and `c"com.apple.quarantine"` are valid NUL-terminated C strings; null buffer queries length.
        let len_after = unsafe {
            getxattr(
                target_c.as_ptr(),
                c"com.apple.quarantine".as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                0,
            )
        };
        assert!(len_after < 0);

        // Idempotent when attribute is already absent.
        super::strip_quarantine(&target);
    }

    #[cfg(windows)]
    #[test]
    fn replace_file_with_optional_backup_rotates_dest_to_backup_zero_copy() {
        let dir = TestDirGuard::new("win_replace_backup");
        let dest = dir.path().join("paper.docx");
        let backup = super::session_backup_path(&dest);

        write_bytes_atomic(&dest, b"payload-v1", false).unwrap();
        let tmp1 = dir.path().join(".paper.tmp1.wordx.tmp");
        fs::write(&tmp1, b"payload-v2").unwrap();
        super::replace_file_with_optional_backup(&tmp1, &dest, Some(&backup)).unwrap();
        assert!(!tmp1.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"payload-v2");
        assert_eq!(fs::read(&backup).unwrap(), b"payload-v1");
        assert_eq!(count_tmp_files(dir.path()), 0);

        // Overwriting an existing backup replaces both cleanly.
        let tmp2 = dir.path().join(".paper.tmp2.wordx.tmp");
        fs::write(&tmp2, b"payload-v3").unwrap();
        super::replace_file_with_optional_backup(&tmp2, &dest, Some(&backup)).unwrap();
        assert!(!tmp2.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"payload-v3");
        assert_eq!(fs::read(&backup).unwrap(), b"payload-v2");
        assert_eq!(count_tmp_files(dir.path()), 0);
    }

    fn build_zip_bytes(entries: &[(&str, &[u8], zip::CompressionMethod)]) -> Vec<u8> {
        use std::io::{Cursor, Write};
        use zip::ZipWriter;
        use zip::write::SimpleFileOptions;

        let mut buf = Cursor::new(Vec::new());
        {
            #[expect(
                clippy::disallowed_methods,
                reason = "test fixture builder constructing synthetic .docx/ZIP bytes in memory"
            )]
            let mut w = ZipWriter::new(&mut buf);
            for (name, data, method) in entries {
                let opts = SimpleFileOptions::default().compression_method(*method);
                w.start_file(*name, opts).unwrap();
                w.write_all(data).unwrap();
            }
            w.finish().unwrap();
        }
        buf.into_inner()
    }

    fn build_minimal_docx(body_text: &str) -> Vec<u8> {
        let doc_xml = format!(
            "<w:document><w:body><w:p><w:r><w:t>{body_text}</w:t></w:r></w:p></w:body></w:document>"
        );
        build_zip_bytes(&[(
            "word/document.xml",
            doc_xml.as_bytes(),
            zip::CompressionMethod::Deflated,
        )])
    }

    #[test]
    fn restore_session_backup_dry_run_validates_without_writing() {
        let dir = TestDirGuard::new("restore_dry_run");
        let target = dir.path().join("manuscript.docx");
        let v1 = build_minimal_docx("v1-backup");
        let v2 = build_minimal_docx("v2-current");

        fs::write(&target, &v1).unwrap();
        let backup = refresh_session_backup(&target).unwrap();
        fs::write(&target, &v2).unwrap();

        let v1_sha = sha256_hex(&v1);
        let v2_sha = sha256_hex(&v2);

        let report = restore_session_backup(&target, Some(&v2_sha), true).unwrap();
        assert!(report.dry_run);
        assert_eq!(report.target, target);
        assert_eq!(report.backup_path, backup);
        assert_eq!(report.backup_sha256, v1_sha);
        assert_eq!(report.backup_bytes, v1.len() as u64);
        assert_eq!(
            report.target_sha256_before.as_deref(),
            Some(v2_sha.as_str())
        );
        assert_eq!(report.target_bytes_before, Some(v2.len() as u64));
        assert_eq!(report.target_sha256_after, None);
        assert_eq!(report.target_bytes_after, None);

        assert_eq!(fs::read(&target).unwrap(), v2);
        assert_eq!(fs::read(&backup).unwrap(), v1);
        assert_eq!(count_tmp_files(dir.path()), 0);
    }

    #[test]
    fn restore_session_backup_live_rollback_replaces_target_and_keeps_backup() {
        let dir = TestDirGuard::new("restore_live");
        let target = dir.path().join("manuscript.docx");
        let v1 = build_minimal_docx("v1-good");
        let v2 = build_minimal_docx("v2-bad");

        fs::write(&target, &v1).unwrap();
        let backup = refresh_session_backup(&target).unwrap();
        fs::write(&target, &v2).unwrap();

        let v1_sha = sha256_hex(&v1);
        let v2_sha = sha256_hex(&v2);

        // Uppercase/whitespace-padded expected_sha256 should normalize and match.
        let report = restore_session_backup(
            &target,
            Some(&format!("  {}  ", v2_sha.to_ascii_uppercase())),
            false,
        )
        .unwrap();
        assert!(!report.dry_run);
        assert_eq!(report.target, target);
        assert_eq!(report.backup_path, backup);
        assert_eq!(report.backup_sha256, v1_sha);
        assert_eq!(report.backup_bytes, v1.len() as u64);
        assert_eq!(
            report.target_sha256_before.as_deref(),
            Some(v2_sha.as_str())
        );
        assert_eq!(report.target_bytes_before, Some(v2.len() as u64));
        assert_eq!(report.target_sha256_after.as_deref(), Some(v1_sha.as_str()));
        assert_eq!(report.target_bytes_after, Some(v1.len() as u64));

        assert_eq!(fs::read(&target).unwrap(), v1);
        assert_eq!(fs::read(&backup).unwrap(), v1);
        let reopened = crate::DocxPackage::open(&target).unwrap();
        assert!(
            reopened
                .read_part_string("word/document.xml")
                .unwrap()
                .contains("v1-good")
        );
        assert_eq!(count_tmp_files(dir.path()), 0);

        // Restoring when target was deleted (with no expected_sha256) recreates target cleanly.
        fs::remove_file(&target).unwrap();
        let recreate = restore_session_backup(&target, None, false).unwrap();
        assert_eq!(recreate.target_sha256_before, None);
        assert_eq!(recreate.target_bytes_before, None);
        assert_eq!(
            recreate.target_sha256_after.as_deref(),
            Some(v1_sha.as_str())
        );
        assert_eq!(fs::read(&target).unwrap(), v1);
        assert_eq!(count_tmp_files(dir.path()), 0);
    }

    #[test]
    fn restore_session_backup_rejects_if_match_mismatch_without_mutating() {
        let dir = TestDirGuard::new("restore_if_match_mismatch");
        let target = dir.path().join("manuscript.docx");
        let v1 = build_minimal_docx("v1-backup");
        let v2 = build_minimal_docx("v2-current");

        fs::write(&target, &v1).unwrap();
        let backup = refresh_session_backup(&target).unwrap();
        fs::write(&target, &v2).unwrap();

        let v2_sha = sha256_hex(&v2);
        let stale_sha = "0000000000000000000000000000000000000000000000000000000000000000";

        for dry_run in [true, false] {
            let err = restore_session_backup(&target, Some(stale_sha), dry_run).unwrap_err();
            match err {
                PkgError::ConcurrentModification { expected, actual } => {
                    assert_eq!(expected, stale_sha);
                    assert_eq!(actual, v2_sha);
                }
                other => panic!("expected ConcurrentModification, got {other:?}"),
            }
            assert_eq!(fs::read(&target).unwrap(), v2);
            assert_eq!(fs::read(&backup).unwrap(), v1);
        }

        // Missing target with Some(expected_sha256) also reports ConcurrentModification("<missing>").
        fs::remove_file(&target).unwrap();
        let err = restore_session_backup(&target, Some(&v2_sha), false).unwrap_err();
        assert!(matches!(
            err,
            PkgError::ConcurrentModification { ref actual, .. } if actual == "<missing>"
        ));
        assert!(!target.exists());
        assert_eq!(count_tmp_files(dir.path()), 0);
    }

    #[test]
    fn restore_session_backup_errors_when_missing_or_invalid_docx() {
        let dir = TestDirGuard::new("restore_missing_invalid");
        let target = dir.path().join("manuscript.docx");
        let current = build_minimal_docx("current");
        fs::write(&target, &current).unwrap();

        // 1. Missing backup file -> NotFound with clear backup path in message.
        let missing_err = restore_session_backup(&target, None, false).unwrap_err();
        match &missing_err {
            PkgError::Io(io_err) => {
                assert_eq!(io_err.kind(), std::io::ErrorKind::NotFound);
                let msg = io_err.to_string();
                assert!(msg.contains("session backup not found"));
                assert!(msg.contains("manuscript.backup_session.docx"));
            }
            other => panic!("expected Io NotFound, got {other:?}"),
        }
        assert_eq!(fs::read(&target).unwrap(), current);

        // 2. Corrupt non-ZIP backup -> Zip error, target untouched.
        let backup = session_backup_path(&target);
        fs::write(&backup, b"not-a-valid-zip-docx").unwrap();
        let corrupt_err = restore_session_backup(&target, None, false).unwrap_err();
        assert!(matches!(corrupt_err, PkgError::Zip(_)));
        assert_eq!(fs::read(&target).unwrap(), current);

        // 3. Valid ZIP without word/document.xml -> MissingPart("word/document.xml"), target untouched.
        fs::write(
            &backup,
            build_zip_bytes(&[("other/part.xml", b"<ok/>", zip::CompressionMethod::Stored)]),
        )
        .unwrap();
        let missing_part_err = restore_session_backup(&target, None, true).unwrap_err();
        assert!(matches!(
            missing_part_err,
            PkgError::MissingPart(ref p) if p == "word/document.xml"
        ));
        assert_eq!(fs::read(&target).unwrap(), current);
        assert_eq!(count_tmp_files(dir.path()), 0);
    }

    #[test]
    fn restore_session_backup_rejects_oversized_backup_without_oom() {
        let dir = TestDirGuard::new("restore_bounded_size");
        let target = dir.path().join("manuscript.docx");
        let current = build_minimal_docx("current");
        fs::write(&target, &current).unwrap();

        // Create a sparse file larger than the bounded backup archive cap (without writing GBs to disk).
        let backup = session_backup_path(&target);
        let f = fs::File::create(&backup).unwrap();
        f.set_len(700 * 1024 * 1024).unwrap();
        drop(f);

        for dry_run in [true, false] {
            let err = restore_session_backup(&target, None, dry_run).unwrap_err();
            assert!(
                matches!(err, PkgError::ZipBombLimitExceeded(_)),
                "expected ZipBombLimitExceeded for oversized backup (dry_run={dry_run}), got {err:?}"
            );
            assert_eq!(fs::read(&target).unwrap(), current);
        }
        assert_eq!(count_tmp_files(dir.path()), 0);
    }

    #[test]
    fn hashing_writer_matches_sha256_file_hex_on_sequential_and_backward_seek_paths() {
        use super::{HashingWriter, sha256_reader_hex};
        use std::io::{Seek, SeekFrom, Write};

        let dir = TestDirGuard::new("hashing_writer_parity");

        // 1. Sequential writes with no-op stream_position() queries must yield Some(digest)
        //    that matches sha256_file_hex byte-for-byte.
        let seq_path = dir.path().join("sequential.bin");
        let seq_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&seq_path)
            .unwrap();
        let mut hw = HashingWriter::new(seq_file);
        hw.write_all(b"header-bytes-").unwrap();
        assert_eq!(hw.stream_position().unwrap(), 13);
        let chunk = vec![0xA5u8; 70_000];
        hw.write_all(&chunk).unwrap();
        assert_eq!(hw.seek(SeekFrom::End(0)).unwrap(), 70_013);
        hw.write_all(b"-trailer").unwrap();
        hw.flush().unwrap();
        let (file, streamed_digest) = hw.into_inner_and_digest();
        drop(file);

        let expected_seq = sha256_file_hex(&seq_path).unwrap();
        assert_eq!(streamed_digest.as_deref(), Some(expected_seq.as_str()));

        // 2. Backward seek overwrite must invalidate the streaming digest (None) so fallback
        //    rewind + sha256_reader_hex matches sha256_file_hex.
        let seek_path = dir.path().join("backward_seek.bin");
        let seek_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&seek_path)
            .unwrap();
        let mut hw2 = HashingWriter::new(seek_file);
        hw2.write_all(b"0000-payload-data").unwrap();
        hw2.seek(SeekFrom::Start(0)).unwrap();
        hw2.write_all(b"CRC!").unwrap();
        hw2.seek(SeekFrom::End(0)).unwrap();
        hw2.write_all(b"-end").unwrap();
        hw2.flush().unwrap();
        let (mut file2, streamed_digest2) = hw2.into_inner_and_digest();
        assert!(
            streamed_digest2.is_none(),
            "backward seek must invalidate streaming SHA-256 digest"
        );
        file2.rewind().unwrap();
        let fallback_digest = sha256_reader_hex(&mut file2).unwrap();
        drop(file2);

        let expected_seek = sha256_file_hex(&seek_path).unwrap();
        assert_eq!(fallback_digest, expected_seek);

        // 3. Forward seek past high-water mark (sparse gap) must also invalidate streaming digest.
        let gap_path = dir.path().join("forward_gap.bin");
        let gap_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&gap_path)
            .unwrap();
        let mut hw3 = HashingWriter::new(gap_file);
        hw3.write_all(b"start").unwrap();
        hw3.seek(SeekFrom::Start(64)).unwrap();
        hw3.write_all(b"after-gap").unwrap();
        hw3.flush().unwrap();
        let (mut file3, streamed_digest3) = hw3.into_inner_and_digest();
        assert!(
            streamed_digest3.is_none(),
            "forward gap seek must invalidate streaming SHA-256 digest"
        );
        file3.rewind().unwrap();
        let fallback_gap = sha256_reader_hex(&mut file3).unwrap();
        drop(file3);

        assert_eq!(fallback_gap, sha256_file_hex(&gap_path).unwrap());
    }
}
