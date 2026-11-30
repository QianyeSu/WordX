use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::PkgError;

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

/// Refreshes the single rolling session backup from `src` using a same-directory
/// temp file and atomic rename so no timestamped backup clutter is ever created.
pub fn refresh_session_backup(src: &Path) -> Result<PathBuf, PkgError> {
    let backup = session_backup_path(src);
    let bytes = fs::read(src)?;
    write_bytes_atomic(&backup, &bytes, false)?;
    Ok(backup)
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

    let file_name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("document.docx");
    let pid = std::process::id();
    let tmp_path = parent.join(format!(".{file_name}.{pid}.wordx.tmp"));

    let write_res = (|| -> Result<(), PkgError> {
        let mut f = fs::File::create(&tmp_path)?;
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
fn replace_file_cross_platform(tmp: &Path, dest: &Path) -> Result<(), PkgError> {
    fs::rename(tmp, dest)?;
    Ok(())
}

#[cfg(windows)]
fn replace_file_cross_platform(tmp: &Path, dest: &Path) -> Result<(), PkgError> {
    // Check if destination is exclusively locked by Word before removing/renaming.
    if dest.exists() {
        if let Err(err) = fs::OpenOptions::new().read(true).write(true).open(dest) {
            if err.raw_os_error() == Some(32) || err.raw_os_error() == Some(33) {
                return Err(PkgError::FileLocked(dest.display().to_string()));
            }
        }
        fs::remove_file(dest)?;
    }
    fs::rename(tmp, dest)?;
    Ok(())
}

/// Clears macOS `com.apple.quarantine` extended attribute if present so Word
/// does not trigger sandbox recovery dialogs on rewritten documents.
pub fn strip_quarantine(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/xattr")
            .args(["-d", "com.apple.quarantine"])
            .arg(path)
            .output();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
    }
}
