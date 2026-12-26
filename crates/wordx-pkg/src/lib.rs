mod atomic;
pub mod scaffold;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub use atomic::{
    RestoreBackupReport, refresh_session_backup, restore_session_backup, session_backup_path,
    sha256_file_hex, sha256_hex, strip_quarantine, write_bytes_atomic,
};
pub use scaffold::{
    DotxInstantiateOpts, NewDocOptions, NewDocPreset, NewDocReport, PaperPreset,
    build_scaffold_bytes, create_new_docx, instantiate_from_dotx,
};

/// Streams any [`std::io::Read`] source through a fixed 64 KiB stack buffer to compute
/// its lowercase hexadecimal SHA-256 digest in `O(1)` memory.
pub fn sha256_reader_hex<R: std::io::Read>(reader: &mut R) -> Result<String, PkgError> {
    atomic::sha256_reader_hex(reader)
}

/// Computes the lowercase hexadecimal SHA-256 digest of `bytes` in pure Rust.
pub fn sha256_bytes_hex(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

/// Errors produced while reading, modifying, or atomically writing `.docx` packages.
#[derive(Debug, Error)]
pub enum PkgError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("ZIP archive error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("UTF-8 decode error in part '{part}': {source}")]
    Utf8 {
        part: String,
        #[source]
        source: std::string::FromUtf8Error,
    },
    #[error("text decode error in part '{part}': {detail}")]
    Encoding { part: String, detail: String },
    #[error("missing required OOXML part: {0}")]
    MissingPart(String),
    #[error("target file is locked by another process (close it in Word first): {0}")]
    FileLocked(String),
    #[error("concurrent modification detected (expected sha256 '{expected}', actual '{actual}')")]
    ConcurrentModification { expected: String, actual: String },
    #[error("ZIP bomb / resource limit exceeded: {0}")]
    ZipBombLimitExceeded(String),
    #[error("invalid/unsafe ZIP part name: {0}")]
    InvalidPartName(String),
    #[error(
        "document is password-protected / encrypted (OLE2 EncryptedPackage); decrypt it in Word before editing with wordx"
    )]
    EncryptedPackage,
}

/// Convenience result alias for [`PkgError`].
pub type PkgResult<T> = Result<T, PkgError>;

/// Resource and ZIP-bomb protection limits enforced when opening or reading `.docx` archives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageLimits {
    /// Maximum number of ZIP entries allowed in the archive.
    pub max_entries: usize,
    /// Maximum uncompressed byte size allowed for any single ZIP entry.
    pub max_part_bytes: u64,
    /// Maximum total declared uncompressed bytes across all entries in the archive.
    pub max_total_uncompressed_bytes: u64,
    /// Maximum allowed `uncompressed / compressed` ratio for entries larger than 1 MiB.
    pub max_compression_ratio: u64,
}

impl Default for PackageLimits {
    fn default() -> Self {
        Self {
            max_entries: 16_384,
            max_part_bytes: 128 * 1024 * 1024,
            max_total_uncompressed_bytes: 512 * 1024 * 1024,
            max_compression_ratio: 100,
        }
    }
}

/// Options controlling atomic save behavior.
#[derive(Debug, Clone)]
pub struct SaveOptions {
    /// Update the single rolling `<stem>.backup_session.docx` before overwriting an existing target.
    pub session_backup: bool,
    /// Clear `com.apple.quarantine` on macOS after atomic replacement.
    pub strip_quarantine: bool,
    /// Optional SHA-256 hex fingerprint expected on disk before overwriting `dest`.
    pub expected_sha256: Option<String>,
}

impl Default for SaveOptions {
    fn default() -> Self {
        Self {
            session_backup: true,
            strip_quarantine: true,
            expected_sha256: None,
        }
    }
}

/// Summary returned after an atomic `.docx` write.
#[derive(Debug, Clone)]
pub struct SaveReport {
    pub destination: PathBuf,
    pub backup_path: Option<PathBuf>,
    pub bytes_written: usize,
    pub raw_copied_entries: usize,
    pub rewritten_entries: usize,
    pub sha256_before: Option<String>,
    pub sha256_after: String,
}

/// Decodes XML/text bytes from a `.docx` part into a UTF-8 `String`, cleanly
/// stripping UTF-8 BOMs and transcoding UTF-16LE / UTF-16BE BOM parts without mojibake.
pub fn decode_xml_bytes_to_string(part: &str, bytes: Vec<u8>) -> Result<String, PkgError> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        let rest = bytes[3..].to_vec();
        return String::from_utf8(rest).map_err(|source| PkgError::Utf8 {
            part: part.to_string(),
            source,
        });
    }
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let is_le = bytes[0] == 0xFF;
        let payload = &bytes[2..];
        if payload.len() % 2 != 0 {
            return Err(PkgError::Encoding {
                part: part.to_string(),
                detail: format!(
                    "truncated UTF-16{} payload ({} odd byte(s) after BOM)",
                    if is_le { "LE" } else { "BE" },
                    payload.len()
                ),
            });
        }
        let units = payload.chunks_exact(2).map(|chunk| {
            let pair = [chunk[0], chunk[1]];
            if is_le {
                u16::from_le_bytes(pair)
            } else {
                u16::from_be_bytes(pair)
            }
        });
        let mut out = String::with_capacity(payload.len() / 2);
        for decoded in char::decode_utf16(units) {
            match decoded {
                Ok(ch) => out.push(ch),
                Err(e) => {
                    return Err(PkgError::Encoding {
                        part: part.to_string(),
                        detail: format!(
                            "invalid UTF-16{} surrogate code unit 0x{:04X}",
                            if is_le { "LE" } else { "BE" },
                            e.unpaired_surrogate()
                        ),
                    });
                }
            }
        }
        return Ok(out);
    }
    String::from_utf8(bytes).map_err(|source| PkgError::Utf8 {
        part: part.to_string(),
        source,
    })
}

#[derive(Debug, Clone)]
enum PackageSource {
    File(PathBuf),
    Bytes(Vec<u8>),
}

/// Lazy OOXML `.docx` container backed by a file path or raw ZIP bytes so
/// untouched entries (such as 600 DPI media) are streamed with zero recompression
/// and zero full-archive RAM retention.
#[derive(Debug, Clone)]
pub struct DocxPackage {
    source: PackageSource,
    raw_entry_names: Option<Vec<String>>,
    has_non_normalized_names: bool,
    has_duplicate_entries: bool,
    original_order: Vec<String>,
    dir_entries: Vec<String>,
    dir_index: HashMap<String, usize>,
    entry_index: HashMap<String, usize>,
    modified_parts: BTreeMap<String, Vec<u8>>,
    removed_parts: BTreeSet<String>,
    limits: PackageLimits,
}

/// Chooses the ZIP compression method for a package part.
///
/// Pre-compressed binary media and font formats are stored uncompressed
/// (`CompressionMethod::Stored`) to skip redundant Deflate passes, while
/// XML/SVG/rels and other compressible entries use `CompressionMethod::Deflated`.
pub fn compression_for_part(name: &str) -> CompressionMethod {
    const PRECOMPRESSED_EXTS: &[&str] = &[
        "png", "jpg", "jpeg", "webp", "gif", "heic", "mp4", "m4a", "mp3", "woff2", "avif",
    ];
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let Some((_, ext)) = base.rsplit_once('.') else {
        return CompressionMethod::Deflated;
    };
    if PRECOMPRESSED_EXTS
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
    {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    }
}

/// Normalizes ZIP entry paths to forward slashes (`/`), preventing Windows backslash corruption.
pub fn normalize_part_name(name: &str) -> String {
    name.replace('\\', "/").trim_start_matches('/').to_string()
}

/// Strictly validates an OOXML ZIP part name and returns its canonical relative path
/// (with leading `/` stripped).
///
/// Rejects empty/whitespace-only names, NUL bytes, ASCII control chars (`< 0x20` or `0x7F`),
/// backslashes (`\`), Windows drive/URI colons (`:`), trailing slashes, empty segments, and
/// `.` / `..` path traversal segments.
pub fn validate_part_name(name: &str) -> Result<String, PkgError> {
    if name.trim().is_empty() {
        return Err(PkgError::InvalidPartName(
            "part name cannot be empty or whitespace-only".to_string(),
        ));
    }
    if name.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(PkgError::InvalidPartName(format!(
            "part name '{name}' contains NUL or ASCII control characters"
        )));
    }
    if name.contains('\\') {
        return Err(PkgError::InvalidPartName(format!(
            "part name '{name}' contains disallowed backslash '\\'"
        )));
    }
    if name.contains(':') {
        return Err(PkgError::InvalidPartName(format!(
            "part name '{name}' contains disallowed colon ':'"
        )));
    }
    let trimmed = name.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.ends_with('/') {
        return Err(PkgError::InvalidPartName(format!(
            "part name '{name}' has empty or trailing-slash path"
        )));
    }
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg.trim().is_empty() || seg == "." || seg == ".." {
            return Err(PkgError::InvalidPartName(format!(
                "part name '{name}' contains invalid path segment '{seg}'"
            )));
        }
    }
    Ok(trimmed.to_string())
}

fn validate_archive_entry_name(raw_name: &str, is_dir: bool) -> Result<String, PkgError> {
    if raw_name.trim().is_empty() {
        return Err(PkgError::InvalidPartName(
            "archive entry name cannot be empty".to_string(),
        ));
    }
    if raw_name.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(PkgError::InvalidPartName(format!(
            "archive entry '{raw_name}' contains NUL or ASCII control characters"
        )));
    }
    if raw_name.contains(':') {
        return Err(PkgError::InvalidPartName(format!(
            "archive entry '{raw_name}' contains disallowed colon ':'"
        )));
    }
    if raw_name.starts_with("\\\\") {
        return Err(PkgError::InvalidPartName(format!(
            "archive entry '{raw_name}' uses disallowed UNC path"
        )));
    }
    let norm = normalize_part_name(raw_name);
    if is_dir && norm.ends_with('/') {
        let stripped = norm.strip_suffix('/').unwrap_or(&norm);
        validate_part_name(stripped)?;
        return Ok(norm);
    }
    validate_part_name(&norm)
}

/// Resolves an internal OOXML relationship `target` relative to `rels_part`
/// (such as `_rels/.rels` or `word/_rels/document.xml.rels`), rejecting
/// directory traversals that escape the package root, backslashes, control chars,
/// and drive colons.
pub fn resolve_rel_target_checked(rels_part: &str, target: &str) -> Result<String, PkgError> {
    let rels_norm = validate_part_name(rels_part)?;
    if target.trim().is_empty() {
        return Err(PkgError::InvalidPartName(format!(
            "empty relationship target in '{rels_part}'"
        )));
    }
    if target.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(PkgError::InvalidPartName(format!(
            "relationship target '{target}' in '{rels_part}' contains control characters"
        )));
    }
    if target.contains('\\') || target.contains(':') {
        return Err(PkgError::InvalidPartName(format!(
            "relationship target '{target}' in '{rels_part}' contains disallowed '\\' or ':'"
        )));
    }

    let rels_segs: Vec<&str> = rels_norm.split('/').collect();
    let base_segments: &[&str] =
        if rels_segs.len() >= 2 && rels_segs[rels_segs.len() - 2] == "_rels" {
            &rels_segs[..rels_segs.len() - 2]
        } else if rels_segs.len() > 1 {
            &rels_segs[..rels_segs.len() - 1]
        } else {
            &[]
        };

    let mut stack: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        base_segments.to_vec()
    };

    let rel_raw = target.trim_start_matches('/');
    if rel_raw.is_empty() || rel_raw.ends_with('/') || rel_raw == "." || rel_raw.ends_with("/.") {
        return Err(PkgError::InvalidPartName(format!(
            "relationship target '{target}' in '{rels_part}' is empty or ends with '/'"
        )));
    }
    for seg in rel_raw.split('/') {
        match seg {
            "" => {
                return Err(PkgError::InvalidPartName(format!(
                    "relationship target '{target}' in '{rels_part}' contains invalid segment '{seg}'"
                )));
            }
            "." => {}
            ".." => {
                if stack.pop().is_none() {
                    return Err(PkgError::InvalidPartName(format!(
                        "relationship target '{target}' in '{rels_part}' escapes package root"
                    )));
                }
            }
            other => {
                if other.trim().is_empty() {
                    return Err(PkgError::InvalidPartName(format!(
                        "relationship target '{target}' in '{rels_part}' contains blank segment"
                    )));
                }
                stack.push(other);
            }
        }
    }

    if stack.is_empty() {
        return Err(PkgError::InvalidPartName(format!(
            "relationship target '{target}' in '{rels_part}' resolves to empty package root"
        )));
    }
    validate_part_name(&stack.join("/"))
}

struct EocdSummary {
    file_len: u64,
    entry_count: u64,
    cd_size: u64,
    cd_abs_offset: u64,
}

fn probe_magic_at<R: Read + Seek>(
    reader: &mut R,
    pos: u64,
    magic: &[u8; 4],
) -> Result<bool, PkgError> {
    reader.seek(SeekFrom::Start(pos))?;
    let mut sig = [0u8; 4];
    let mut filled = 0usize;
    while filled < sig.len() {
        let n = reader.read(&mut sig[filled..])?;
        if n == 0 {
            return Ok(false);
        }
        filled += n;
    }
    Ok(&sig == magic)
}

fn try_read_z64_eocd_at<R: Read + Seek>(
    reader: &mut R,
    pos: u64,
    locator64_abs: u64,
    exact_end: bool,
) -> Result<Option<(u64, u64, u64, u64)>, PkgError> {
    if pos.saturating_add(56) > locator64_abs {
        return Ok(None);
    }
    reader.seek(SeekFrom::Start(pos))?;
    let mut z64 = [0u8; 56];
    reader.read_exact(&mut z64)?;
    if z64[0..4] != [0x50, 0x4b, 0x06, 0x06] {
        return Ok(None);
    }
    let record_size = u64::from_le_bytes(z64[4..12].try_into().unwrap_or([0; 8]));
    let Some(total_len) = 12u64.checked_add(record_size) else {
        return Ok(None);
    };
    let Some(end_pos) = pos.checked_add(total_len) else {
        return Ok(None);
    };
    if (exact_end && end_pos != locator64_abs) || end_pos > locator64_abs {
        return Ok(None);
    }
    let entry_count = u64::from_le_bytes(z64[32..40].try_into().unwrap_or([0; 8]));
    let cd_size = u64::from_le_bytes(z64[40..48].try_into().unwrap_or([0; 8]));
    let cd_offset = u64::from_le_bytes(z64[48..56].try_into().unwrap_or([0; 8]));
    Ok(Some((pos, entry_count, cd_size, cd_offset)))
}

fn find_z64_eocd<R: Read + Seek>(
    reader: &mut R,
    z64_rel_off: u64,
    locator64_abs: u64,
) -> Result<Option<(u64, u64, u64, u64)>, PkgError> {
    // 1. Standard 56-byte ZIP64 EOCD immediately preceding the locator (works for any SFX offset).
    if let Some(abutting) = locator64_abs.checked_sub(56) {
        if abutting >= z64_rel_off {
            if let Some(found) = try_read_z64_eocd_at(reader, abutting, locator64_abs, true)? {
                return Ok(Some(found));
            }
        }
    }
    // 2. Zero-offset (non-SFX) direct lookup.
    if let Some(found) = try_read_z64_eocd_at(reader, z64_rel_off, locator64_abs, false)? {
        return Ok(Some(found));
    }
    // 3. Bounded backwards scan for extensible ZIP64 EOCD + SFX offset.
    const SCAN_WINDOW: u64 = 1024 * 1024;
    const CHUNK_SIZE: usize = 64 * 1024;
    let scan_floor = z64_rel_off.max(locator64_abs.saturating_sub(SCAN_WINDOW));
    let mut chunk_end = locator64_abs;
    let mut buf = Vec::new();
    while chunk_end > scan_floor.saturating_add(55) {
        let chunk_start = chunk_end.saturating_sub(CHUNK_SIZE as u64).max(scan_floor);
        let read_len = usize::try_from(chunk_end - chunk_start).unwrap_or(CHUNK_SIZE);
        buf.resize(read_len, 0);
        reader.seek(SeekFrom::Start(chunk_start))?;
        reader.read_exact(&mut buf)?;
        if buf.len() >= 4 {
            for idx in (0..=buf.len() - 4).rev() {
                if buf[idx..idx + 4] == [0x50, 0x4b, 0x06, 0x06] {
                    let cand = chunk_start + u64::try_from(idx).unwrap_or(0);
                    if let Some(found) = try_read_z64_eocd_at(reader, cand, locator64_abs, true)? {
                        return Ok(Some(found));
                    }
                }
            }
        }
        if chunk_start == scan_floor {
            break;
        }
        chunk_end = chunk_start.saturating_add(3).min(chunk_end);
    }
    Ok(None)
}

fn probe_cd_start_valid<R: Read + Seek>(
    reader: &mut R,
    cand: u64,
    eocd_abs: u64,
    cd_size: u64,
) -> Result<bool, PkgError> {
    const CDFH_SIG: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];
    if cd_size < 46 || cand.saturating_add(cd_size) > eocd_abs {
        return Ok(false);
    }
    reader.seek(SeekFrom::Start(cand))?;
    let mut hdr = [0u8; 46];
    let mut filled = 0usize;
    while filled < hdr.len() {
        let n = reader.read(&mut hdr[filled..])?;
        if n == 0 {
            return Ok(false);
        }
        filled += n;
    }
    if hdr[0..4] != CDFH_SIG {
        return Ok(false);
    }
    let fname_len = u64::from(u16::from_le_bytes([hdr[28], hdr[29]]));
    let extra_len = u64::from(u16::from_le_bytes([hdr[30], hdr[31]]));
    let comment_len = u64::from(u16::from_le_bytes([hdr[32], hdr[33]]));
    let entry_len = 46u64 + fname_len + extra_len + comment_len;
    if entry_len > cd_size {
        return Ok(false);
    }
    if entry_len < cd_size {
        return probe_magic_at(reader, cand + entry_len, &CDFH_SIG);
    }
    Ok(true)
}

fn find_cd_abs_offset<R: Read + Seek>(
    reader: &mut R,
    eocd_abs: u64,
    cd_offset_rel: u64,
    cd_size: u64,
) -> Result<u64, PkgError> {
    const CDFH_SIG: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];
    const SCAN_WINDOW: u64 = 1024 * 1024;
    const CHUNK_SIZE: usize = 64 * 1024;
    if cd_size == 0 {
        return Ok(cd_offset_rel.min(eocd_abs));
    }
    if let Some(abutting) = eocd_abs.checked_sub(cd_size) {
        if abutting >= cd_offset_rel && probe_cd_start_valid(reader, abutting, eocd_abs, cd_size)? {
            return Ok(abutting);
        }
    }
    if cd_offset_rel.saturating_add(cd_size) <= eocd_abs
        && probe_cd_start_valid(reader, cd_offset_rel, eocd_abs, cd_size)?
    {
        return Ok(cd_offset_rel);
    }
    // Bounded backwards scan from `eocd_abs - cd_size` down to `max(cd_offset_rel, max_start - 1 MiB)`.
    // Scanning backwards handles arbitrary-size SFX stubs with padding/ZIP64 trailers and avoids
    // false hits on embedded ZIPs inside `word/embeddings/`.
    let max_start = eocd_abs.saturating_sub(cd_size);
    let scan_floor = cd_offset_rel.max(max_start.saturating_sub(SCAN_WINDOW));
    let mut chunk_end = max_start.saturating_add(4).min(eocd_abs);
    let mut buf = Vec::new();
    while chunk_end > scan_floor.saturating_add(3) {
        let chunk_start = chunk_end.saturating_sub(CHUNK_SIZE as u64).max(scan_floor);
        let read_len = usize::try_from(chunk_end - chunk_start).unwrap_or(CHUNK_SIZE);
        buf.resize(read_len, 0);
        reader.seek(SeekFrom::Start(chunk_start))?;
        reader.read_exact(&mut buf)?;
        if buf.len() >= 4 {
            for idx in (0..=buf.len() - 4).rev() {
                if buf[idx..idx + 4] == CDFH_SIG {
                    let cand = chunk_start + u64::try_from(idx).unwrap_or(0);
                    if cand <= max_start && probe_cd_start_valid(reader, cand, eocd_abs, cd_size)? {
                        return Ok(cand);
                    }
                }
            }
        }
        if chunk_start == scan_floor {
            break;
        }
        chunk_end = chunk_start.saturating_add(3).min(chunk_end);
    }
    Ok(cd_offset_rel)
}

fn read_eocd_summary<R: Read + Seek>(reader: &mut R) -> Result<Option<EocdSummary>, PkgError> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    if file_len < 22 {
        return Ok(None);
    }

    let tail_len = usize::try_from(file_len.min(22 + 65_535)).unwrap_or(22 + 65_535);
    let tail_start = file_len - u64::try_from(tail_len).unwrap_or(0);
    reader.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; tail_len];
    reader.read_exact(&mut tail)?;

    let mut eocd_pos = None;
    for pos in (0..=tail_len - 22).rev() {
        if tail[pos..pos + 4] == [0x50, 0x4b, 0x05, 0x06] {
            let comment_len = usize::from(u16::from_le_bytes([tail[pos + 20], tail[pos + 21]]));
            if pos + 22 + comment_len == tail_len {
                eocd_pos = Some(pos);
                break;
            }
        }
    }

    let Some(pos) = eocd_pos else {
        return Ok(None);
    };

    let mut entry_count = u64::from(u16::from_le_bytes([tail[pos + 10], tail[pos + 11]]));
    let mut cd_size = u64::from(u32::from_le_bytes([
        tail[pos + 12],
        tail[pos + 13],
        tail[pos + 14],
        tail[pos + 15],
    ]));
    let mut cd_offset = u64::from(u32::from_le_bytes([
        tail[pos + 16],
        tail[pos + 17],
        tail[pos + 18],
        tail[pos + 19],
    ]));

    let eocd_abs = tail_start + u64::try_from(pos).unwrap_or(0);
    let mut base_offset: Option<u64> = None;

    // Always probe for a ZIP64 EOCD Locator immediately before EOCD, even if EOCD32 fields are
    // below sentinel thresholds (e.g., ZIP64 archives with an SFX stub and < 65535 entries).
    if let Some(locator64_abs) = eocd_abs.checked_sub(20) {
        reader.seek(SeekFrom::Start(locator64_abs))?;
        let mut loc = [0u8; 20];
        reader.read_exact(&mut loc)?;
        if loc[0..4] == [0x50, 0x4b, 0x06, 0x07] {
            let z64_rel_off = u64::from_le_bytes(loc[8..16].try_into().unwrap_or([0; 8]));
            if let Some((z64_abs, z64_entries, z64_cd_size, z64_cd_offset)) =
                find_z64_eocd(reader, z64_rel_off, locator64_abs)?
            {
                if let Some(shift) = z64_abs.checked_sub(z64_rel_off) {
                    base_offset = Some(shift);
                }
                if entry_count == u64::from(u16::MAX) {
                    entry_count = z64_entries;
                }
                if cd_size == u64::from(u32::MAX) {
                    cd_size = z64_cd_size;
                }
                if cd_offset == u64::from(u32::MAX) {
                    cd_offset = z64_cd_offset;
                }
            }
        }
    }

    let cd_abs_offset = match base_offset {
        Some(shift) => {
            let cand = shift.saturating_add(cd_offset);
            if cd_size == 0 || probe_cd_start_valid(reader, cand, eocd_abs, cd_size)? {
                cand
            } else {
                find_cd_abs_offset(reader, eocd_abs, cd_offset, cd_size)?
            }
        }
        None => find_cd_abs_offset(reader, eocd_abs, cd_offset, cd_size)?,
    };

    Ok(Some(EocdSummary {
        file_len,
        entry_count,
        cd_size,
        cd_abs_offset,
    }))
}

fn max_cd_bytes_for_limits(limits: &PackageLimits) -> u64 {
    const MAX_CD_BYTES: u64 = 32 * 1024 * 1024;
    (limits.max_entries as u64)
        .saturating_mul(4096)
        .max(1024 * 1024)
        .min(MAX_CD_BYTES)
}

pub(crate) fn max_backup_archive_bytes(limits: &PackageLimits) -> u64 {
    limits
        .max_total_uncompressed_bytes
        .saturating_add(max_cd_bytes_for_limits(limits))
        .saturating_add(64 * 1024 * 1024)
}

fn preflight_eocd_limits<R: Read + Seek>(
    reader: &mut R,
    limits: &PackageLimits,
) -> Result<(), PkgError> {
    let Some(summary) = read_eocd_summary(reader)? else {
        return Ok(());
    };
    if summary.entry_count > limits.max_entries as u64 {
        return Err(PkgError::ZipBombLimitExceeded(format!(
            "archive declares {} entries, exceeding max_entries={}",
            summary.entry_count, limits.max_entries
        )));
    }
    let max_cd_for_limits = max_cd_bytes_for_limits(limits);
    if summary.cd_size > max_cd_for_limits {
        return Err(PkgError::ZipBombLimitExceeded(format!(
            "central directory size {} bytes exceeds limit {} bytes",
            summary.cd_size, max_cd_for_limits
        )));
    }
    Ok(())
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn decode_cp437_cow(raw: &[u8]) -> Cow<'_, str> {
    #[rustfmt::skip]
    const CP437_HIGH: [char; 128] = [
        '\u{00c7}', '\u{00fc}', '\u{00e9}', '\u{00e2}', '\u{00e4}', '\u{00e0}', '\u{00e5}', '\u{00e7}',
        '\u{00ea}', '\u{00eb}', '\u{00e8}', '\u{00ef}', '\u{00ee}', '\u{00ec}', '\u{00c4}', '\u{00c5}',
        '\u{00c9}', '\u{00e6}', '\u{00c6}', '\u{00f4}', '\u{00f6}', '\u{00f2}', '\u{00fb}', '\u{00f9}',
        '\u{00ff}', '\u{00d6}', '\u{00dc}', '\u{00a2}', '\u{00a3}', '\u{00a5}', '\u{20a7}', '\u{0192}',
        '\u{00e1}', '\u{00ed}', '\u{00f3}', '\u{00fa}', '\u{00f1}', '\u{00d1}', '\u{00aa}', '\u{00ba}',
        '\u{00bf}', '\u{2310}', '\u{00ac}', '\u{00bd}', '\u{00bc}', '\u{00a1}', '\u{00ab}', '\u{00bb}',
        '\u{2591}', '\u{2592}', '\u{2593}', '\u{2502}', '\u{2524}', '\u{2561}', '\u{2562}', '\u{2556}',
        '\u{2555}', '\u{2563}', '\u{2551}', '\u{2557}', '\u{255d}', '\u{255c}', '\u{255b}', '\u{2510}',
        '\u{2514}', '\u{2534}', '\u{252c}', '\u{251c}', '\u{2500}', '\u{253c}', '\u{255e}', '\u{255f}',
        '\u{255a}', '\u{2554}', '\u{2569}', '\u{2566}', '\u{2560}', '\u{2550}', '\u{256c}', '\u{2567}',
        '\u{2568}', '\u{2564}', '\u{2565}', '\u{2559}', '\u{2558}', '\u{2552}', '\u{2553}', '\u{256b}',
        '\u{256a}', '\u{2518}', '\u{250c}', '\u{2588}', '\u{2584}', '\u{258c}', '\u{2590}', '\u{2580}',
        '\u{03b1}', '\u{00df}', '\u{0393}', '\u{03c0}', '\u{03a3}', '\u{03c3}', '\u{00b5}', '\u{03c4}',
        '\u{03a6}', '\u{0398}', '\u{03a9}', '\u{03b4}', '\u{221e}', '\u{03c6}', '\u{03b5}', '\u{2229}',
        '\u{2261}', '\u{00b1}', '\u{2265}', '\u{2264}', '\u{2320}', '\u{2321}', '\u{00f7}', '\u{2248}',
        '\u{00b0}', '\u{2219}', '\u{00b7}', '\u{221a}', '\u{207f}', '\u{00b2}', '\u{25a0}', '\u{00a0}',
    ];
    if let Ok(utf8) = std::str::from_utf8(raw) {
        return Cow::Borrowed(utf8);
    }
    let decoded: String = raw
        .iter()
        .map(|&b| {
            if b < 0x80 {
                char::from(b)
            } else {
                CP437_HIGH[usize::from(b - 0x80)]
            }
        })
        .collect();
    Cow::Owned(decoded)
}

fn decode_cd_entry_name<'a>(raw_name: &'a [u8], extra: &'a [u8]) -> Cow<'a, str> {
    const INFOZIP_UNICODE_PATH_ID: u16 = 0x7075;
    let mut name_crc: Option<u32> = None;
    let mut pos = 0usize;
    while pos + 4 <= extra.len() {
        let header_id = u16::from_le_bytes([extra[pos], extra[pos + 1]]);
        let data_len = usize::from(u16::from_le_bytes([extra[pos + 2], extra[pos + 3]]));
        let data_start = pos + 4;
        let Some(data_end) = data_start.checked_add(data_len) else {
            break;
        };
        if data_end > extra.len() {
            break;
        }
        if header_id == INFOZIP_UNICODE_PATH_ID && data_len >= 5 {
            let block = &extra[data_start..data_end];
            if block[0] == 1 {
                let expected_crc = u32::from_le_bytes([block[1], block[2], block[3], block[4]]);
                let actual_crc = *name_crc.get_or_insert_with(|| crc32_ieee(raw_name));
                if expected_crc == actual_crc {
                    if let Ok(unicode_name) = std::str::from_utf8(&block[5..]) {
                        return Cow::Borrowed(unicode_name);
                    }
                }
            }
        }
        pos = data_end;
    }
    decode_cp437_cow(raw_name)
}

fn read_raw_cd_entry_names<R: Read + Seek>(
    reader: &mut R,
    limits: &PackageLimits,
) -> Result<Vec<String>, PkgError> {
    let Some(summary) = read_eocd_summary(reader)? else {
        return Ok(Vec::new());
    };
    if summary.cd_size == 0
        || summary.cd_abs_offset.saturating_add(summary.cd_size) > summary.file_len
    {
        return Ok(Vec::new());
    }
    let max_cd_for_limits = max_cd_bytes_for_limits(limits);
    if summary.cd_size > max_cd_for_limits {
        return Err(PkgError::ZipBombLimitExceeded(format!(
            "central directory size {} bytes exceeds limit {} bytes",
            summary.cd_size, max_cd_for_limits
        )));
    }
    let Ok(cd_size_usize) = usize::try_from(summary.cd_size) else {
        return Err(PkgError::ZipBombLimitExceeded(format!(
            "central directory size {} bytes overflows platform usize",
            summary.cd_size
        )));
    };

    reader.seek(SeekFrom::Start(summary.cd_abs_offset))?;
    let mut cd_buf = vec![0u8; cd_size_usize];
    reader.read_exact(&mut cd_buf)?;

    let mut names = Vec::new();
    let mut cursor = 0usize;
    while cursor + 46 <= cd_buf.len() {
        if cd_buf[cursor..cursor + 4] != [0x50, 0x4b, 0x01, 0x02] {
            break;
        }
        if names.len() >= limits.max_entries {
            return Err(PkgError::ZipBombLimitExceeded(format!(
                "archive entry count exceeds max_entries={}",
                limits.max_entries
            )));
        }
        let version_made_by_os = cd_buf[cursor + 5];
        let external_attrs = u32::from_le_bytes([
            cd_buf[cursor + 38],
            cd_buf[cursor + 39],
            cd_buf[cursor + 40],
            cd_buf[cursor + 41],
        ]);
        let fname_len = usize::from(u16::from_le_bytes([
            cd_buf[cursor + 28],
            cd_buf[cursor + 29],
        ]));
        let extra_len = usize::from(u16::from_le_bytes([
            cd_buf[cursor + 30],
            cd_buf[cursor + 31],
        ]));
        let comment_len = usize::from(u16::from_le_bytes([
            cd_buf[cursor + 32],
            cd_buf[cursor + 33],
        ]));
        let name_start = cursor + 46;
        let name_end = name_start + fname_len;
        if name_end > cd_buf.len() {
            break;
        }
        let extra_end = name_end.saturating_add(extra_len).min(cd_buf.len());
        let raw_name =
            decode_cd_entry_name(&cd_buf[name_start..name_end], &cd_buf[name_end..extra_end]);
        let is_attr_dir = match version_made_by_os {
            0 => (external_attrs & 0x10) != 0,
            _ => ((external_attrs >> 16) & 0o170_000) == 0o040_000,
        };
        let is_dir = is_attr_dir || raw_name.ends_with('/') || raw_name.ends_with('\\');
        names.push(validate_archive_entry_name(&raw_name, is_dir)?);
        cursor = name_end
            .saturating_add(extra_len)
            .saturating_add(comment_len);
    }
    Ok(names)
}

fn is_zip_entry_dir<R: Read>(raw_file: &zip::read::ZipFile<'_, R>, raw_name: &str) -> bool {
    raw_file.is_dir()
        || raw_name.ends_with('/')
        || raw_name.ends_with('\\')
        || raw_file
            .unix_mode()
            .is_some_and(|mode| (mode & 0o170_000) == 0o040_000)
}

struct EntryIndexBuild {
    original_order: Vec<String>,
    dir_entries: Vec<String>,
    dir_index: HashMap<String, usize>,
    entry_index: HashMap<String, usize>,
    has_non_normalized_names: bool,
    has_duplicate_entries: bool,
}

fn build_entry_index<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    limits: &PackageLimits,
) -> Result<EntryIndexBuild, PkgError> {
    const RATIO_MIN_BYTES: u64 = 1024 * 1024;
    let len = archive.len();
    if len > limits.max_entries {
        return Err(PkgError::ZipBombLimitExceeded(format!(
            "archive has {len} entries, exceeding max_entries={}",
            limits.max_entries
        )));
    }
    let mut original_order = Vec::with_capacity(len);
    let mut dir_entries = Vec::new();
    let mut dir_index = HashMap::new();
    let mut entry_index = HashMap::with_capacity(len);
    let mut exact_file_seen = HashSet::with_capacity(len);
    let mut exact_dir_seen = HashSet::new();
    let mut seen_all = HashSet::with_capacity(len);
    let mut has_non_normalized_names = false;
    let mut has_duplicate_entries = false;
    let mut total_uncompressed = 0u64;
    for i in 0..len {
        let raw_file = archive.by_index_raw(i)?;
        let uncompressed = raw_file.size();
        let compressed = raw_file.compressed_size();
        let raw_name = raw_file.name()?;
        let is_dir = is_zip_entry_dir(&raw_file, &raw_name);
        let norm = validate_archive_entry_name(&raw_name, is_dir)?;
        if raw_name != norm {
            has_non_normalized_names = true;
        }

        if uncompressed > limits.max_part_bytes {
            return Err(PkgError::ZipBombLimitExceeded(format!(
                "part '{norm}' declares {uncompressed} bytes, exceeding max_part_bytes={}",
                limits.max_part_bytes
            )));
        }
        total_uncompressed = total_uncompressed.saturating_add(uncompressed);
        if total_uncompressed > limits.max_total_uncompressed_bytes {
            return Err(PkgError::ZipBombLimitExceeded(format!(
                "archive total uncompressed size {total_uncompressed} bytes exceeds max_total_uncompressed_bytes={}",
                limits.max_total_uncompressed_bytes
            )));
        }
        if uncompressed > RATIO_MIN_BYTES
            && (compressed == 0 || uncompressed / compressed > limits.max_compression_ratio)
        {
            return Err(PkgError::ZipBombLimitExceeded(format!(
                "part '{norm}' compression ratio ({uncompressed}:{compressed}) exceeds max_compression_ratio={}:1",
                limits.max_compression_ratio
            )));
        }

        if !seen_all.insert(norm.clone()) {
            has_duplicate_entries = true;
        }

        if is_dir {
            if raw_name == norm && exact_dir_seen.insert(norm.clone()) {
                dir_index.insert(norm.clone(), i);
            } else {
                dir_index.entry(norm.clone()).or_insert(i);
            }
            dir_entries.push(norm);
        } else {
            if raw_name == norm && exact_file_seen.insert(norm.clone()) {
                entry_index.insert(norm.clone(), i);
            } else {
                entry_index.entry(norm.clone()).or_insert(i);
            }
            original_order.push(norm);
        }
    }
    Ok(EntryIndexBuild {
        original_order,
        dir_entries,
        dir_index,
        entry_index,
        has_non_normalized_names,
        has_duplicate_entries,
    })
}

fn read_bounded_zip_entry<R: Read>(
    entry: &mut zip::read::ZipFile<'_, R>,
    part_name: &str,
    max_part_bytes: u64,
) -> Result<Vec<u8>, PkgError> {
    let declared = entry.size();
    if declared > max_part_bytes {
        return Err(PkgError::ZipBombLimitExceeded(format!(
            "part '{part_name}' declares {declared} bytes, exceeding max_part_bytes={max_part_bytes}"
        )));
    }
    let init_cap = declared.min(1024 * 1024) as usize;
    let mut buf = Vec::with_capacity(init_cap);
    let limit = max_part_bytes.saturating_add(1);
    if let Err(err) = entry.by_ref().take(limit).read_to_end(&mut buf) {
        if err.kind() == std::io::ErrorKind::InvalidData
            && err
                .to_string()
                .contains("larger than its declared uncompressed size")
        {
            return Err(PkgError::ZipBombLimitExceeded(format!(
                "part '{part_name}' decompressed beyond declared size ({declared} bytes)"
            )));
        }
        return Err(err.into());
    }
    if (buf.len() as u64) > max_part_bytes {
        return Err(PkgError::ZipBombLimitExceeded(format!(
            "part '{part_name}' decompressed beyond max_part_bytes={max_part_bytes}"
        )));
    }
    Ok(buf)
}

fn read_batch_from_archive<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    targets: &[(String, usize)],
    max_part_bytes: u64,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), PkgError> {
    for (norm, idx) in targets {
        let mut file = archive.by_index(*idx)?;
        let data = read_bounded_zip_entry(&mut file, norm, max_part_bytes)?;
        out.insert(norm.clone(), data);
    }
    Ok(())
}

fn read_prefixes_from_archive<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    targets: &[(String, usize)],
    max_bytes: usize,
    max_part_bytes: u64,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), PkgError> {
    for (norm, idx) in targets {
        let file = archive.by_index(*idx)?;
        if file.size() > max_part_bytes {
            return Err(PkgError::ZipBombLimitExceeded(format!(
                "part '{norm}' declares {} bytes, exceeding max_part_bytes={max_part_bytes}",
                file.size()
            )));
        }
        let mut buf = Vec::with_capacity(max_bytes.min(file.size() as usize));
        file.take(max_bytes as u64).read_to_end(&mut buf)?;
        out.insert(norm.clone(), buf);
    }
    Ok(())
}

struct IndexedArchive {
    raw_entry_names: Option<Vec<String>>,
    has_non_normalized_names: bool,
    has_duplicate_entries: bool,
    original_order: Vec<String>,
    dir_entries: Vec<String>,
    dir_index: HashMap<String, usize>,
    entry_index: HashMap<String, usize>,
}

enum Ole2Probe {
    NotOle2,
    Encrypted,
    UnencryptedCfb,
}

fn cfb_dir_entry_name_matches_encrypted(entry: &[u8]) -> Option<bool> {
    if entry.len() < 128 {
        return None;
    }
    let obj_type = entry[66];
    if !matches!(obj_type, 1 | 2 | 5) {
        return None;
    }
    let name_len = usize::from(u16::from_le_bytes([entry[64], entry[65]]));
    if !(2..=64).contains(&name_len) || name_len % 2 != 0 {
        return None;
    }
    let mut name_utf16 = Vec::with_capacity(name_len / 2);
    for pair in entry[..name_len].chunks_exact(2) {
        let code = u16::from_le_bytes([pair[0], pair[1]]);
        if code == 0 {
            break;
        }
        name_utf16.push(code);
    }
    let decoded = String::from_utf16(&name_utf16).ok()?;
    let is_enc = decoded.eq_ignore_ascii_case("EncryptedPackage")
        || decoded.eq_ignore_ascii_case("EncryptionInfo");
    Some(is_enc)
}

fn resolve_cfb_fat_sector<R: Read + Seek>(
    reader: &mut R,
    sector_size: usize,
    inline_difat: &[u32; 109],
    first_difat_sector: u32,
    num_difat_sectors: u32,
    fat_idx: usize,
) -> Option<u32> {
    const SPECIAL_SECTOR: u32 = 0xFFFF_FFFC;
    if let Some(&sec) = inline_difat.get(fat_idx) {
        return (sec < SPECIAL_SECTOR).then_some(sec);
    }
    let entries_per_difat = (sector_size / 4).checked_sub(1)?;
    if entries_per_difat == 0 {
        return None;
    }
    let rem = fat_idx - inline_difat.len();
    let hop = rem / entries_per_difat;
    let slot = rem % entries_per_difat;
    let max_hops = usize::try_from(num_difat_sectors)
        .unwrap_or(usize::MAX)
        .min(256);
    if hop >= max_hops {
        return None;
    }

    let sector_bytes_u64 = u64::try_from(sector_size).ok()?;
    let mut cur_difat = first_difat_sector;
    let mut visited = HashSet::new();
    for step in 0..=hop {
        if cur_difat >= SPECIAL_SECTOR || !visited.insert(cur_difat) {
            return None;
        }
        let sec_base = (u64::from(cur_difat) + 1).checked_mul(sector_bytes_u64)?;
        if step == hop {
            let slot_off = sec_base.checked_add(u64::try_from(slot * 4).ok()?)?;
            reader.seek(SeekFrom::Start(slot_off)).ok()?;
            let mut bytes = [0u8; 4];
            reader.read_exact(&mut bytes).ok()?;
            let fat_sec = u32::from_le_bytes(bytes);
            return (fat_sec < SPECIAL_SECTOR).then_some(fat_sec);
        }
        let next_off = sec_base.checked_add(u64::try_from(entries_per_difat * 4).ok()?)?;
        reader.seek(SeekFrom::Start(next_off)).ok()?;
        let mut next_bytes = [0u8; 4];
        reader.read_exact(&mut next_bytes).ok()?;
        cur_difat = u32::from_le_bytes(next_bytes);
    }
    None
}

fn inspect_ole2_cfb_encryption<R: Read + Seek>(reader: &mut R) -> Result<Ole2Probe, PkgError> {
    const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    const SPECIAL_SECTOR: u32 = 0xFFFF_FFFC;
    const MAX_DIR_SECTORS: usize = 256;

    reader.seek(SeekFrom::Start(0))?;
    let mut hdr = [0u8; 512];
    let mut filled = 0usize;
    while filled < hdr.len() {
        let n = match reader.read(&mut hdr[filled..]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        };
        filled += n;
    }
    if filled < 8 || hdr[..8] != OLE2_MAGIC {
        return Ok(Ole2Probe::NotOle2);
    }
    if filled < 512 {
        return Ok(Ole2Probe::Encrypted);
    }

    let major = u16::from_le_bytes([hdr[26], hdr[27]]);
    let byte_order = u16::from_le_bytes([hdr[28], hdr[29]]);
    let sector_shift = u16::from_le_bytes([hdr[30], hdr[31]]);
    let sector_size: usize = match (major, sector_shift) {
        (3, 9) => 512,
        (4, 12) => 4096,
        _ => return Ok(Ole2Probe::Encrypted),
    };
    if byte_order != 0xFFFE {
        return Ok(Ole2Probe::Encrypted);
    }

    let first_dir_sector = u32::from_le_bytes([hdr[48], hdr[49], hdr[50], hdr[51]]);
    if first_dir_sector >= SPECIAL_SECTOR {
        return Ok(Ole2Probe::Encrypted);
    }
    let first_difat_sector = u32::from_le_bytes([hdr[68], hdr[69], hdr[70], hdr[71]]);
    let num_difat_sectors = u32::from_le_bytes([hdr[72], hdr[73], hdr[74], hdr[75]]);

    let mut difat = [0xFFFF_FFFFu32; 109];
    for (idx, chunk) in hdr[76..512].chunks_exact(4).enumerate() {
        difat[idx] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }

    let mut sector_buf = vec![0u8; sector_size];
    let mut visited = HashSet::new();
    let mut cur_sector = first_dir_sector;
    let mut saw_valid_entry = false;
    let entries_per_fat = sector_size / 4;

    for _ in 0..MAX_DIR_SECTORS {
        if cur_sector >= SPECIAL_SECTOR || !visited.insert(cur_sector) {
            break;
        }
        let Some(offset) =
            (u64::from(cur_sector) + 1).checked_mul(u64::try_from(sector_size).unwrap_or(512))
        else {
            break;
        };
        reader.seek(SeekFrom::Start(offset))?;
        if reader.read_exact(&mut sector_buf).is_err() {
            break;
        }
        for entry in sector_buf.chunks_exact(128) {
            if let Some(is_enc) = cfb_dir_entry_name_matches_encrypted(entry) {
                saw_valid_entry = true;
                if is_enc {
                    return Ok(Ole2Probe::Encrypted);
                }
            }
        }

        let Ok(cur_usize) = usize::try_from(cur_sector) else {
            break;
        };
        let fat_idx = cur_usize / entries_per_fat;
        let in_fat = cur_usize % entries_per_fat;
        let Some(fat_sector) = resolve_cfb_fat_sector(
            reader,
            sector_size,
            &difat,
            first_difat_sector,
            num_difat_sectors,
            fat_idx,
        ) else {
            break;
        };
        let Some(fat_sec_off) = (u64::from(fat_sector) + 1)
            .checked_mul(u64::try_from(sector_size).unwrap_or(512))
            .and_then(|base| base.checked_add(u64::try_from(in_fat * 4).unwrap_or(0)))
        else {
            break;
        };
        reader.seek(SeekFrom::Start(fat_sec_off))?;
        let mut next_bytes = [0u8; 4];
        if reader.read_exact(&mut next_bytes).is_err() {
            break;
        }
        cur_sector = u32::from_le_bytes(next_bytes);
    }

    if saw_valid_entry {
        Ok(Ole2Probe::UnencryptedCfb)
    } else {
        Ok(Ole2Probe::Encrypted)
    }
}

fn check_ole2_encrypted_header<R: Read + Seek>(reader: &mut R) -> Result<(), PkgError> {
    let probe = inspect_ole2_cfb_encryption(reader)?;
    reader.seek(SeekFrom::Start(0))?;
    match probe {
        Ole2Probe::Encrypted => Err(PkgError::EncryptedPackage),
        Ole2Probe::NotOle2 | Ole2Probe::UnencryptedCfb => Ok(()),
    }
}

fn open_archive_with_limits<R: Read + Seek>(
    mut reader: R,
    limits: &PackageLimits,
) -> Result<IndexedArchive, PkgError> {
    check_ole2_encrypted_header(&mut reader)?;
    preflight_eocd_limits(&mut reader, limits)?;
    reader.seek(SeekFrom::Start(0))?;
    let mut archive = ZipArchive::new(reader)?;
    let has_duplicate_names = archive.metadata().has_duplicate_names();
    let built = build_entry_index(&mut archive, limits)?;
    let raw_entry_names = if has_duplicate_names {
        let mut inner = archive.into_inner();
        Some(read_raw_cd_entry_names(&mut inner, limits)?)
    } else {
        None
    };
    Ok(IndexedArchive {
        raw_entry_names,
        has_non_normalized_names: built.has_non_normalized_names,
        has_duplicate_entries: built.has_duplicate_entries,
        original_order: built.original_order,
        dir_entries: built.dir_entries,
        dir_index: built.dir_index,
        entry_index: built.entry_index,
    })
}

pub(crate) fn validate_docx_reader<R: Read + Seek>(
    mut reader: R,
    limits: &PackageLimits,
) -> Result<(), PkgError> {
    check_ole2_encrypted_header(&mut reader)?;
    preflight_eocd_limits(&mut reader, limits)?;
    reader.seek(SeekFrom::Start(0))?;
    let mut archive = ZipArchive::new(reader)?;
    let built = build_entry_index(&mut archive, limits)?;
    let Some(&doc_idx) = built.entry_index.get("word/document.xml") else {
        return Err(PkgError::MissingPart("word/document.xml".to_string()));
    };
    let mut doc_entry = archive.by_index(doc_idx)?;
    let _ = read_bounded_zip_entry(&mut doc_entry, "word/document.xml", limits.max_part_bytes)?;
    Ok(())
}

fn canonical_same_existing_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn collect_archive_part_sizes<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    entry_index: &HashMap<String, usize>,
    removed_parts: &BTreeSet<String>,
    modified_parts: &BTreeMap<String, Vec<u8>>,
    sizes: &mut BTreeMap<String, u64>,
) -> Result<(), PkgError> {
    for (name, &idx) in entry_index {
        if !removed_parts.contains(name) && !modified_parts.contains_key(name) {
            let file = archive.by_index_raw(idx)?;
            sizes.insert(name.clone(), file.size());
        }
    }
    Ok(())
}

fn archive_parts_differ_from_modified<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    from_archive: &[(String, usize)],
    modified_parts: &BTreeMap<String, Vec<u8>>,
    max_part_bytes: u64,
) -> Result<bool, PkgError> {
    // Pass 1: O(1) Central Directory uncompressed-size check with zero decompression/RAM.
    for (name, idx) in from_archive {
        let raw_file = archive.by_index_raw(*idx)?;
        if raw_file.size() != modified_parts[name].len() as u64 {
            return Ok(true);
        }
    }

    // Pass 2: only decompress & compare bytes when all modified part lengths match originals.
    let mut originals = BTreeMap::new();
    read_batch_from_archive(archive, from_archive, max_part_bytes, &mut originals)?;
    for (name, new_bytes) in modified_parts {
        if originals.get(name) != Some(new_bytes) {
            return Ok(true);
        }
    }
    Ok(false)
}

impl DocxPackage {
    /// Opens a `.docx` file from disk using default [`PackageLimits`], indexing its
    /// Central Directory without decompressing media entries into memory.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, PkgError> {
        Self::open_with_limits(path, PackageLimits::default())
    }

    /// Opens a `.docx` file from disk while enforcing custom [`PackageLimits`].
    pub fn open_with_limits(
        path: impl AsRef<Path>,
        limits: PackageLimits,
    ) -> Result<Self, PkgError> {
        let path = path.as_ref().to_path_buf();
        let file = BufReader::new(fs::File::open(&path)?);
        let indexed = open_archive_with_limits(file, &limits)?;
        Ok(Self {
            source: PackageSource::File(path),
            raw_entry_names: indexed.raw_entry_names,
            has_non_normalized_names: indexed.has_non_normalized_names,
            has_duplicate_entries: indexed.has_duplicate_entries,
            original_order: indexed.original_order,
            dir_entries: indexed.dir_entries,
            dir_index: indexed.dir_index,
            entry_index: indexed.entry_index,
            modified_parts: BTreeMap::new(),
            removed_parts: BTreeSet::new(),
            limits,
        })
    }

    /// Loads a `.docx` container from raw ZIP bytes using default [`PackageLimits`].
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, PkgError> {
        Self::from_bytes_with_limits(bytes, PackageLimits::default())
    }

    /// Loads a `.docx` container from raw ZIP bytes while enforcing custom [`PackageLimits`].
    pub fn from_bytes_with_limits(bytes: Vec<u8>, limits: PackageLimits) -> Result<Self, PkgError> {
        let indexed = open_archive_with_limits(Cursor::new(bytes.as_slice()), &limits)?;
        Ok(Self {
            source: PackageSource::Bytes(bytes),
            raw_entry_names: indexed.raw_entry_names,
            has_non_normalized_names: indexed.has_non_normalized_names,
            has_duplicate_entries: indexed.has_duplicate_entries,
            original_order: indexed.original_order,
            dir_entries: indexed.dir_entries,
            dir_index: indexed.dir_index,
            entry_index: indexed.entry_index,
            modified_parts: BTreeMap::new(),
            removed_parts: BTreeSet::new(),
            limits,
        })
    }

    /// Returns all active ZIP entry names in archive order (plus newly added parts).
    pub fn part_names(&self) -> Vec<String> {
        let mut names = Vec::with_capacity(self.original_order.len() + self.modified_parts.len());
        let mut seen = HashSet::with_capacity(self.original_order.len());
        for name in &self.original_order {
            if !self.removed_parts.contains(name) && seen.insert(name.as_str()) {
                names.push(name.clone());
            }
        }
        for name in self.modified_parts.keys() {
            if !self.removed_parts.contains(name) && seen.insert(name.as_str()) {
                names.push(name.clone());
            }
        }
        names
    }

    /// Returns sorted active part names that have been created or modified in memory.
    pub fn modified_part_names(&self) -> Vec<&str> {
        self.modified_parts
            .keys()
            .filter(|name| !self.removed_parts.contains(*name))
            .map(String::as_str)
            .collect()
    }

    /// Returns `true` if `name` exists in the active package (`O(1)` lookup).
    pub fn has_part(&self, name: &str) -> bool {
        let norm = normalize_part_name(name);
        if self.removed_parts.contains(&norm) {
            return false;
        }
        self.modified_parts.contains_key(&norm) || self.entry_index.contains_key(&norm)
    }

    /// Reads raw bytes for `name` (reflecting any in-memory edits) via `O(1)` ZIP index lookup.
    pub fn read_part_bytes(&self, name: &str) -> Result<Vec<u8>, PkgError> {
        let norm = validate_part_name(name)?;
        if self.removed_parts.contains(&norm) {
            return Err(PkgError::MissingPart(norm));
        }
        if let Some(bytes) = self.modified_parts.get(&norm) {
            return Ok(bytes.clone());
        }
        let Some(&idx) = self.entry_index.get(&norm) else {
            return Err(PkgError::MissingPart(norm));
        };
        match &self.source {
            PackageSource::File(path) => {
                let mut archive = ZipArchive::new(BufReader::new(fs::File::open(path)?))?;
                let mut file = archive.by_index(idx)?;
                read_bounded_zip_entry(&mut file, &norm, self.limits.max_part_bytes)
            }
            PackageSource::Bytes(bytes) => {
                let mut archive = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
                let mut file = archive.by_index(idx)?;
                read_bounded_zip_entry(&mut file, &norm, self.limits.max_part_bytes)
            }
        }
    }

    /// Reads UTF-8 / BOM-encoded XML/text content for `name`.
    pub fn read_part_string(&self, name: &str) -> Result<String, PkgError> {
        let norm = validate_part_name(name)?;
        let bytes = self.read_part_bytes(&norm)?;
        decode_xml_bytes_to_string(&norm, bytes)
    }

    /// Reads raw bytes for multiple parts under a single underlying `ZipArchive` open,
    /// reflecting in-memory edits and silently skipping absent or removed parts.
    pub fn read_parts_batch(&self, names: &[&str]) -> Result<BTreeMap<String, Vec<u8>>, PkgError> {
        let mut out = BTreeMap::new();
        let mut seen = HashSet::with_capacity(names.len());
        let mut from_archive: Vec<(String, usize)> = Vec::new();

        for raw in names {
            let norm = validate_part_name(raw)?;
            if !seen.insert(norm.clone()) || self.removed_parts.contains(&norm) {
                continue;
            }
            if let Some(bytes) = self.modified_parts.get(&norm) {
                out.insert(norm, bytes.clone());
            } else if let Some(&idx) = self.entry_index.get(&norm) {
                from_archive.push((norm, idx));
            }
        }

        if !from_archive.is_empty() {
            from_archive.sort_unstable_by_key(|(_, idx)| *idx);
            match &self.source {
                PackageSource::File(path) => {
                    let mut archive = ZipArchive::new(BufReader::new(fs::File::open(path)?))?;
                    read_batch_from_archive(
                        &mut archive,
                        &from_archive,
                        self.limits.max_part_bytes,
                        &mut out,
                    )?;
                }
                PackageSource::Bytes(bytes) => {
                    let mut archive = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
                    read_batch_from_archive(
                        &mut archive,
                        &from_archive,
                        self.limits.max_part_bytes,
                        &mut out,
                    )?;
                }
            }
        }

        Ok(out)
    }

    /// Reads up to `max_bytes` leading bytes for each requested part in one archive pass,
    /// avoiding full decompression of large media blobs.
    pub fn read_part_prefixes_batch(
        &self,
        names: &[&str],
        max_bytes: usize,
    ) -> Result<BTreeMap<String, Vec<u8>>, PkgError> {
        let mut out = BTreeMap::new();
        let mut seen = HashSet::with_capacity(names.len());
        let mut from_archive: Vec<(String, usize)> = Vec::new();

        for raw in names {
            let norm = validate_part_name(raw)?;
            if !seen.insert(norm.clone()) || self.removed_parts.contains(&norm) {
                continue;
            }
            if let Some(bytes) = self.modified_parts.get(&norm) {
                out.insert(norm, bytes[..bytes.len().min(max_bytes)].to_vec());
            } else if let Some(&idx) = self.entry_index.get(&norm) {
                from_archive.push((norm, idx));
            }
        }

        if !from_archive.is_empty() {
            from_archive.sort_unstable_by_key(|(_, idx)| *idx);
            match &self.source {
                PackageSource::File(path) => {
                    let mut archive = ZipArchive::new(BufReader::new(fs::File::open(path)?))?;
                    read_prefixes_from_archive(
                        &mut archive,
                        &from_archive,
                        max_bytes,
                        self.limits.max_part_bytes,
                        &mut out,
                    )?;
                }
                PackageSource::Bytes(bytes) => {
                    let mut archive = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
                    read_prefixes_from_archive(
                        &mut archive,
                        &from_archive,
                        max_bytes,
                        self.limits.max_part_bytes,
                        &mut out,
                    )?;
                }
            }
        }

        Ok(out)
    }

    /// Reads UTF-8 XML/text content for multiple parts under a single underlying `ZipArchive` open,
    /// reflecting in-memory edits and silently skipping absent or removed parts.
    pub fn read_parts_batch_strings(
        &self,
        names: &[&str],
    ) -> Result<BTreeMap<String, String>, PkgError> {
        let raw = self.read_parts_batch(names)?;
        let mut out = BTreeMap::new();
        for (part, bytes) in raw {
            let text = decode_xml_bytes_to_string(&part, bytes)?;
            out.insert(part, text);
        }
        Ok(out)
    }

    /// Validates `name` and inserts or replaces a part in memory without mutating untouched entries.
    pub fn try_set_part_bytes(
        &mut self,
        name: impl AsRef<str>,
        data: Vec<u8>,
    ) -> Result<(), PkgError> {
        let norm = validate_part_name(name.as_ref())?;
        self.removed_parts.remove(&norm);
        self.modified_parts.insert(norm, data);
        Ok(())
    }

    /// Validates `name` and inserts or replaces a UTF-8 part in memory.
    pub fn try_set_part_string(
        &mut self,
        name: impl AsRef<str>,
        content: &str,
    ) -> Result<(), PkgError> {
        self.try_set_part_bytes(name, content.as_bytes().to_vec())
    }

    /// Inserts or replaces a part in memory without mutating untouched entries.
    /// Unsafe/invalid traversal part names are ignored; prefer [`Self::try_set_part_bytes`]
    /// when propagating validation errors.
    pub fn set_part_bytes(&mut self, name: impl AsRef<str>, data: Vec<u8>) {
        if let Ok(norm) = validate_archive_entry_name(name.as_ref(), false) {
            self.removed_parts.remove(&norm);
            self.modified_parts.insert(norm, data);
        }
    }

    /// Convenience helper for setting a UTF-8 part in memory.
    pub fn set_part_string(&mut self, name: impl AsRef<str>, content: &str) {
        self.set_part_bytes(name, content.as_bytes().to_vec());
    }

    /// Marks an entry for removal upon serialization.
    pub fn remove_part(&mut self, name: &str) {
        let norm = normalize_part_name(name);
        self.modified_parts.remove(&norm);
        if self.entry_index.contains_key(&norm) {
            self.removed_parts.insert(norm);
        }
    }

    fn all_archive_names_iter(&self) -> impl Iterator<Item = &str> {
        let raw_opt = self.raw_entry_names.as_deref();
        let file_iter = raw_opt
            .unwrap_or(&self.original_order)
            .iter()
            .map(String::as_str);
        let dir_iter = if raw_opt.is_some() {
            [].iter()
        } else {
            self.dir_entries.iter()
        }
        .map(String::as_str);
        file_iter.chain(dir_iter)
    }

    /// Returns normalized ZIP entry names that appear more than once in the raw Central Directory
    /// (excluding entries marked for removal), paired with their occurrence counts.
    pub fn duplicate_zip_entries(&self) -> Vec<(String, usize)> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for name in self.all_archive_names_iter() {
            if !self.removed_parts.contains(name) {
                *counts.entry(name).or_insert(0) += 1;
            }
        }
        counts
            .into_iter()
            .filter_map(|(name, count)| (count > 1).then(|| (name.to_string(), count)))
            .collect()
    }

    /// Returns groups of distinct active entry names that differ only by ASCII letter case
    /// (e.g., `word/media/Image1.png` vs `word/media/image1.png`).
    pub fn case_colliding_zip_entries(&self) -> Vec<Vec<String>> {
        let mut by_lower: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for name in self.all_archive_names_iter() {
            if !self.removed_parts.contains(name) {
                by_lower
                    .entry(name.to_ascii_lowercase())
                    .or_default()
                    .insert(name.to_string());
            }
        }
        for name in self.modified_parts.keys() {
            if !self.removed_parts.contains(name) {
                by_lower
                    .entry(name.to_ascii_lowercase())
                    .or_default()
                    .insert(name.clone());
            }
        }
        by_lower
            .into_values()
            .filter_map(|group| (group.len() > 1).then(|| group.into_iter().collect()))
            .collect()
    }

    /// Returns the uncompressed byte size of `name` without decompressing its payload.
    pub fn part_size(&self, name: &str) -> Result<u64, PkgError> {
        let norm = validate_part_name(name)?;
        if self.removed_parts.contains(&norm) {
            return Err(PkgError::MissingPart(norm));
        }
        if let Some(bytes) = self.modified_parts.get(&norm) {
            return Ok(bytes.len() as u64);
        }
        let Some(&idx) = self.entry_index.get(&norm) else {
            return Err(PkgError::MissingPart(norm));
        };
        match &self.source {
            PackageSource::File(path) => {
                let mut archive = ZipArchive::new(BufReader::new(fs::File::open(path)?))?;
                let file = archive.by_index_raw(idx)?;
                Ok(file.size())
            }
            PackageSource::Bytes(bytes) => {
                let mut archive = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
                let file = archive.by_index_raw(idx)?;
                Ok(file.size())
            }
        }
    }

    /// Returns a map of every active part name to its uncompressed byte size in one archive pass.
    pub fn part_sizes(&self) -> Result<BTreeMap<String, u64>, PkgError> {
        let mut sizes = BTreeMap::new();
        let needs_archive = self
            .entry_index
            .keys()
            .any(|k| !self.removed_parts.contains(k) && !self.modified_parts.contains_key(k));

        if needs_archive {
            match &self.source {
                PackageSource::File(path) => {
                    let mut archive = ZipArchive::new(BufReader::new(fs::File::open(path)?))?;
                    collect_archive_part_sizes(
                        &mut archive,
                        &self.entry_index,
                        &self.removed_parts,
                        &self.modified_parts,
                        &mut sizes,
                    )?;
                }
                PackageSource::Bytes(bytes) => {
                    let mut archive = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
                    collect_archive_part_sizes(
                        &mut archive,
                        &self.entry_index,
                        &self.removed_parts,
                        &self.modified_parts,
                        &mut sizes,
                    )?;
                }
            }
        }

        for (name, bytes) in &self.modified_parts {
            if !self.removed_parts.contains(name) {
                sizes.insert(name.clone(), bytes.len() as u64);
            }
        }

        Ok(sizes)
    }

    fn write_archive_entries<R: Read + Seek, W: Write + Seek>(
        &self,
        archive: &mut ZipArchive<R>,
        writer: &mut ZipWriter<W>,
    ) -> Result<(usize, usize), PkgError> {
        let mut raw_copied = 0usize;
        let mut rewritten = 0usize;
        let mut written_files = HashSet::with_capacity(archive.len());
        let mut written_dirs = HashSet::new();

        for i in 0..archive.len() {
            let raw_file = archive.by_index_raw(i)?;
            let raw_name = raw_file.name()?;
            let is_dir = is_zip_entry_dir(&raw_file, &raw_name);
            let norm = validate_archive_entry_name(&raw_name, is_dir)?;
            if self.removed_parts.contains(&norm) {
                continue;
            }
            if is_dir {
                if self.dir_index.get(&norm) != Some(&i) || !written_dirs.insert(norm.clone()) {
                    continue;
                }
                if raw_name != norm {
                    drop(raw_file);
                    let opts = SimpleFileOptions::default().unix_permissions(0o755);
                    writer.add_directory(&norm, opts)?;
                    rewritten += 1;
                } else {
                    writer.raw_copy_file(raw_file)?;
                    raw_copied += 1;
                }
                continue;
            }

            if self.entry_index.get(&norm) != Some(&i) || !written_files.insert(norm.clone()) {
                continue;
            }

            if let Some(new_bytes) = self.modified_parts.get(&norm) {
                drop(raw_file);
                let opts =
                    SimpleFileOptions::default().compression_method(compression_for_part(&norm));
                writer.start_file(&norm, opts)?;
                writer.write_all(new_bytes)?;
                rewritten += 1;
            } else if raw_name != norm {
                // Normalize backslash or leading-slash entry names into valid OOXML ZIP paths.
                drop(raw_file);
                let mut entry = archive.by_index(i)?;
                let buf = read_bounded_zip_entry(&mut entry, &norm, self.limits.max_part_bytes)?;
                let opts =
                    SimpleFileOptions::default().compression_method(compression_for_part(&norm));
                writer.start_file(&norm, opts)?;
                writer.write_all(&buf)?;
                rewritten += 1;
            } else {
                writer.raw_copy_file(raw_file)?;
                raw_copied += 1;
            }
        }

        for (name, data) in &self.modified_parts {
            if !written_files.contains(name.as_str()) && !self.removed_parts.contains(name) {
                let opts =
                    SimpleFileOptions::default().compression_method(compression_for_part(name));
                writer.start_file(name, opts)?;
                writer.write_all(data)?;
                rewritten += 1;
            }
        }

        Ok((raw_copied, rewritten))
    }

    fn write_to_zip<W: Write + Seek>(
        &self,
        writer: &mut ZipWriter<W>,
    ) -> Result<(usize, usize), PkgError> {
        match &self.source {
            PackageSource::File(path) => {
                let mut archive = ZipArchive::new(BufReader::new(fs::File::open(path)?))?;
                self.write_archive_entries(&mut archive, writer)
                // `archive` and its read `File` handle drop at end of scope.
            }
            PackageSource::Bytes(bytes) => {
                let mut archive = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
                self.write_archive_entries(&mut archive, writer)
            }
        }
    }

    /// Serializes the package into ZIP bytes, using `raw_copy_file` for all
    /// untouched entries so media compression and CRCs stay byte-identical.
    pub fn save_to_bytes(&self) -> Result<(Vec<u8>, usize, usize), PkgError> {
        let cap = match &self.source {
            PackageSource::File(p) => fs::metadata(p).map(|m| m.len() as usize).unwrap_or(0),
            PackageSource::Bytes(b) => b.len(),
        };
        let mut out = Cursor::new(Vec::with_capacity(cap + 4096));
        let (raw_copied, rewritten) = {
            // Core in-memory ZIP serializer preserving untouched media entries via raw_copy_file.
            #[allow(clippy::disallowed_methods)]
            let mut writer = ZipWriter::new(&mut out);
            let counts = self.write_to_zip(&mut writer)?;
            writer.finish()?;
            counts
        };
        Ok((out.into_inner(), raw_copied, rewritten))
    }

    /// Returns the lowercase SHA-256 hex digest of the opened `.docx` container.
    pub fn sha256_hex(&self) -> String {
        match &self.source {
            PackageSource::File(path) => sha256_file_hex(path).unwrap_or_default(),
            PackageSource::Bytes(bytes) => sha256_hex(bytes),
        }
    }

    /// Returns `true` if saving this package would alter archive bytes or
    /// repair duplicate/non-normalized ZIP entries.
    pub fn has_effective_changes(&self) -> Result<bool, PkgError> {
        if !self.removed_parts.is_empty()
            || self.raw_entry_names.is_some()
            || self.has_duplicate_entries
            || self.entry_index.len() != self.original_order.len()
            || self.has_non_normalized_names
        {
            return Ok(true);
        }
        if self.modified_parts.is_empty() {
            return Ok(false);
        }
        let mut from_archive: Vec<(String, usize)> = Vec::with_capacity(self.modified_parts.len());
        for name in self.modified_parts.keys() {
            let Some(&idx) = self.entry_index.get(name) else {
                return Ok(true);
            };
            from_archive.push((name.clone(), idx));
        }
        from_archive.sort_unstable_by_key(|(_, idx)| *idx);

        match &self.source {
            PackageSource::File(path) => {
                let mut archive = ZipArchive::new(BufReader::new(fs::File::open(path)?))?;
                archive_parts_differ_from_modified(
                    &mut archive,
                    &from_archive,
                    &self.modified_parts,
                    self.limits.max_part_bytes,
                )
            }
            PackageSource::Bytes(bytes) => {
                let mut archive = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
                archive_parts_differ_from_modified(
                    &mut archive,
                    &from_archive,
                    &self.modified_parts,
                    self.limits.max_part_bytes,
                )
            }
        }
    }

    /// Saves the package atomically by streaming directly to a same-directory temp file
    /// via `ZipWriter::new(BufWriter::new(tmp_file))` (`raw_copy_file` for untouched parts),
    /// refreshing the single rolling `*.backup_session.docx` when enabled, and clearing
    /// macOS quarantine.
    ///
    /// When saving in place with zero effective changes (and no duplicate or backslash-laden
    /// ZIP entries to normalize), short-circuits with zero disk writes and preserves `mtime`.
    pub fn save_atomic(
        &self,
        dest: impl AsRef<Path>,
        opts: SaveOptions,
    ) -> Result<SaveReport, PkgError> {
        let dest = dest.as_ref();
        let sha256_before = if dest.exists() {
            Some(sha256_file_hex(dest)?)
        } else {
            None
        };
        if let Some(ref expected) = opts.expected_sha256 {
            let expected_norm = expected.trim().to_ascii_lowercase();
            let actual = sha256_before.as_deref().unwrap_or("<missing>");
            if actual != expected_norm {
                return Err(PkgError::ConcurrentModification {
                    expected: expected_norm,
                    actual: actual.to_string(),
                });
            }
        }

        if let PackageSource::File(ref src) = self.source {
            if sha256_before.is_some()
                && canonical_same_existing_file(src, dest)
                && !self.has_effective_changes()?
            {
                let sha256_after = sha256_before.clone().unwrap_or_default();
                return Ok(SaveReport {
                    destination: dest.to_path_buf(),
                    backup_path: None,
                    bytes_written: 0,
                    raw_copied_entries: 0,
                    rewritten_entries: 0,
                    sha256_before,
                    sha256_after,
                });
            }
        }

        let wants_backup = opts.session_backup && sha256_before.is_some();
        #[cfg(windows)]
        let windows_backup_target = wants_backup.then(|| session_backup_path(dest));

        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }

        let tmp_path = atomic::temp_path_for(dest);
        #[cfg(not(windows))]
        type WriteRes = (usize, usize, usize, String, Option<PathBuf>);
        #[cfg(windows)]
        type WriteRes = (usize, usize, usize, String);

        let write_res = (|| -> Result<WriteRes, PkgError> {
            let tmp_file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            let buf_writer = BufWriter::with_capacity(64 * 1024, tmp_file);
            // Core streaming atomic ZIP writer targeting same-directory temp file before rename.
            #[allow(clippy::disallowed_methods)]
            let mut zip_writer = ZipWriter::new(buf_writer);
            let (raw_copied_entries, rewritten_entries) = self.write_to_zip(&mut zip_writer)?;
            let mut buf_writer = zip_writer.finish()?;
            buf_writer.flush()?;
            let mut tmp_file = buf_writer.into_inner().map_err(|e| e.into_error())?;
            let bytes_written = usize::try_from(tmp_file.metadata()?.len()).unwrap_or(usize::MAX);
            tmp_file.rewind()?;
            let sha256_after = sha256_reader_hex(&mut tmp_file)?;
            tmp_file.sync_all()?;
            drop(tmp_file);
            // Any read File handle inside `write_to_zip` is already dropped before replacing `dest`.
            #[cfg(not(windows))]
            let backup_path = if wants_backup {
                let target_backup = session_backup_path(dest);
                let backup_tmp = atomic::stage_file_copy_to_temp(dest, &target_backup)?;
                if let Err(err) = atomic::replace_file_cross_platform(&tmp_path, dest) {
                    if backup_tmp.exists() {
                        let _ = fs::remove_file(&backup_tmp);
                    }
                    return Err(err);
                }
                if let Err(err) = atomic::replace_file_cross_platform(&backup_tmp, &target_backup) {
                    if backup_tmp.exists() {
                        let _ = fs::remove_file(&backup_tmp);
                    }
                    return Err(err);
                }
                Some(target_backup)
            } else {
                atomic::replace_file_cross_platform(&tmp_path, dest)?;
                None
            };
            #[cfg(windows)]
            atomic::replace_file_with_optional_backup(
                &tmp_path,
                dest,
                windows_backup_target.as_deref(),
            )?;
            #[cfg(not(windows))]
            {
                Ok((
                    bytes_written,
                    raw_copied_entries,
                    rewritten_entries,
                    sha256_after,
                    backup_path,
                ))
            }
            #[cfg(windows)]
            {
                Ok((
                    bytes_written,
                    raw_copied_entries,
                    rewritten_entries,
                    sha256_after,
                ))
            }
        })();

        if write_res.is_err() && tmp_path.exists() {
            let _ = fs::remove_file(&tmp_path);
        }
        #[cfg(not(windows))]
        let (bytes_written, raw_copied_entries, rewritten_entries, sha256_after, backup_path) =
            write_res?;
        #[cfg(windows)]
        let (bytes_written, raw_copied_entries, rewritten_entries, sha256_after) = write_res?;
        #[cfg(windows)]
        let backup_path = windows_backup_target;

        if opts.strip_quarantine {
            strip_quarantine(dest);
        }

        Ok(SaveReport {
            destination: dest.to_path_buf(),
            backup_path,
            bytes_written,
            raw_copied_entries,
            rewritten_entries,
            sha256_before,
            sha256_after,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_sample_docx_bytes(extra_entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            // Test fixture builder constructing synthetic .docx ZIP bytes in memory.
            #[allow(clippy::disallowed_methods)]
            let mut w = ZipWriter::new(&mut buf);
            let deflated =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            w.start_file("word/document.xml", deflated).unwrap();
            w.write_all(b"<w:document><w:body><w:p/></w:body></w:document>")
                .unwrap();

            for (name, data, method) in extra_entries {
                let opts = SimpleFileOptions::default().compression_method(*method);
                w.start_file(*name, opts).unwrap();
                w.write_all(data).unwrap();
            }
            w.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn raw_copy_preserves_media_crc_and_compression() {
        let png_bytes = vec![0x89, 0x50, 0x4E, 0x47, 1, 2, 3, 4, 5, 6, 7, 8];
        let src_bytes = build_sample_docx_bytes(&[(
            "word/media/fig1.png",
            &png_bytes,
            CompressionMethod::Stored,
        )]);

        let orig_crc = {
            let mut ar = ZipArchive::new(Cursor::new(&src_bytes)).unwrap();
            let f = ar.by_name("word/media/fig1.png").unwrap();
            (f.crc32(), f.compression())
        };

        let mut pkg = DocxPackage::from_bytes(src_bytes).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            "<w:document><w:body><w:p><w:r><w:t>edited</w:t></w:r></w:p></w:body></w:document>",
        );

        let (out_bytes, raw_copied, rewritten) = pkg.save_to_bytes().unwrap();
        assert_eq!(raw_copied, 1);
        assert_eq!(rewritten, 1);

        let mut ar = ZipArchive::new(Cursor::new(&out_bytes)).unwrap();
        let mut media = ar.by_name("word/media/fig1.png").unwrap();
        assert_eq!(media.crc32(), orig_crc.0);
        assert_eq!(media.compression(), orig_crc.1);
        let mut read_back = Vec::new();
        media.read_to_end(&mut read_back).unwrap();
        assert_eq!(read_back, png_bytes);
    }

    #[test]
    fn normalizes_windows_backslashes_in_zip_paths() {
        assert_eq!(
            normalize_part_name(r"\word\media\image1.png"),
            "word/media/image1.png"
        );
        let src = build_sample_docx_bytes(&[]);
        let mut pkg = DocxPackage::from_bytes(src).unwrap();
        pkg.set_part_bytes(r"word\media\image1.png", vec![9, 8, 7]);
        assert!(pkg.has_part("word/media/image1.png"));
        let (out_bytes, _, _) = pkg.save_to_bytes().unwrap();
        let ar = ZipArchive::new(Cursor::new(&out_bytes)).unwrap();
        assert!(
            ar.file_names()
                .any(|n| n.as_deref().ok() == Some("word/media/image1.png"))
        );
        assert!(
            !ar.file_names()
                .any(|n| n.map(|s| s.contains('\\')).unwrap_or(false))
        );
    }

    #[test]
    fn single_rolling_session_backup_leaves_no_clutter() {
        let _base_dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_test");
        let base_dir = _base_dir_guard.path().to_path_buf();

        let target = base_dir.join("paper.docx");
        let v1 = build_sample_docx_bytes(&[("word/tag.txt", b"v1", CompressionMethod::Stored)]);
        fs::write(&target, &v1).unwrap();

        let mut pkg1 = DocxPackage::open(&target).unwrap();
        pkg1.set_part_bytes("word/tag.txt", b"v2".to_vec());
        let rep1 = pkg1.save_atomic(&target, SaveOptions::default()).unwrap();
        let backup = rep1.backup_path.unwrap();
        assert_eq!(backup, base_dir.join("paper.backup_session.docx"));
        assert_eq!(
            DocxPackage::open(&backup)
                .unwrap()
                .read_part_bytes("word/tag.txt")
                .unwrap(),
            b"v1"
        );

        let mut pkg2 = DocxPackage::open(&target).unwrap();
        pkg2.set_part_bytes("word/tag.txt", b"v3".to_vec());
        pkg2.save_atomic(&target, SaveOptions::default()).unwrap();

        // Only paper.docx and paper.backup_session.docx should exist.
        let mut entries: Vec<String> = fs::read_dir(&base_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        assert_eq!(entries, vec!["paper.backup_session.docx", "paper.docx"]);
        assert_eq!(
            DocxPackage::open(&backup)
                .unwrap()
                .read_part_bytes("word/tag.txt")
                .unwrap(),
            b"v2"
        );
    }

    #[test]
    fn enforces_expected_sha256_before_modifying_target() {
        let _base_dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_sha_test");
        let base_dir = _base_dir_guard.path().to_path_buf();

        let target = base_dir.join("paper.docx");
        let v1 = build_sample_docx_bytes(&[("word/tag.txt", b"v1", CompressionMethod::Stored)]);
        fs::write(&target, &v1).unwrap();

        let mut pkg = DocxPackage::open(&target).unwrap();
        let initial_hash = pkg.sha256_hex();
        assert_eq!(initial_hash, sha256_hex(&v1));

        // Simulate external concurrent edit on disk before save_atomic runs.
        let v_ext = build_sample_docx_bytes(&[("word/tag.txt", b"ext", CompressionMethod::Stored)]);
        fs::write(&target, &v_ext).unwrap();

        pkg.set_part_bytes("word/tag.txt", b"v2".to_vec());
        let err = pkg
            .save_atomic(
                &target,
                SaveOptions {
                    session_backup: true,
                    strip_quarantine: false,
                    expected_sha256: Some(initial_hash.to_ascii_uppercase()),
                },
            )
            .unwrap_err();
        assert!(matches!(err, PkgError::ConcurrentModification { .. }));
        // Must not overwrite target or create session backup on conflict.
        assert_eq!(fs::read(&target).unwrap(), v_ext);
        assert!(!session_backup_path(&target).exists());

        // Matching current disk hash succeeds.
        let ext_hash = sha256_hex(&v_ext);
        let rep = pkg
            .save_atomic(
                &target,
                SaveOptions {
                    session_backup: true,
                    strip_quarantine: false,
                    expected_sha256: Some(ext_hash),
                },
            )
            .unwrap();
        assert!(rep.backup_path.is_some());
        assert_eq!(
            DocxPackage::open(&target)
                .unwrap()
                .read_part_bytes("word/tag.txt")
                .unwrap(),
            b"v2"
        );
    }

    #[test]
    fn streams_large_binary_media_preserving_crc_with_o1_lookup_and_cross_path_save() {
        let _base_dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_stream_test");
        let base_dir = _base_dir_guard.path().to_path_buf();

        let src_path = base_dir.join("src.docx");
        let out_path = base_dir.join("out.docx");
        let large_bin: Vec<u8> = (0..(512 * 1024))
            .map(|i| ((i * 31 + 7) % 251) as u8)
            .collect();
        let src_bytes = build_sample_docx_bytes(&[
            (
                "word/media/large.bin",
                &large_bin,
                CompressionMethod::Stored,
            ),
            (
                "word/styles.xml",
                b"<w:styles/>",
                CompressionMethod::Deflated,
            ),
        ]);
        fs::write(&src_path, &src_bytes).unwrap();

        let orig_crc = {
            let mut ar = ZipArchive::new(Cursor::new(&src_bytes)).unwrap();
            let f = ar.by_name("word/media/large.bin").unwrap();
            (f.crc32(), f.compression())
        };

        let mut pkg = DocxPackage::open(&src_path).unwrap();
        assert!(pkg.has_part("word/media/large.bin"));
        assert!(pkg.has_part(r"\word\styles.xml"));
        assert!(!pkg.has_part("word/nonexistent.xml"));
        assert!(matches!(
            pkg.read_part_bytes("word/nonexistent.xml"),
            Err(PkgError::MissingPart(_))
        ));
        assert_eq!(
            pkg.read_part_bytes("word/media/large.bin").unwrap(),
            large_bin
        );

        pkg.set_part_string("word/document.xml", "<w:document><w:body/></w:document>");
        pkg.remove_part("word/styles.xml");
        assert!(!pkg.has_part("word/styles.xml"));

        // Cross-path atomic save (to out_path, leaving src_path untouched).
        let rep = pkg
            .save_atomic(
                &out_path,
                SaveOptions {
                    session_backup: true,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        assert_eq!(rep.raw_copied_entries, 1);
        assert_eq!(rep.rewritten_entries, 1);
        assert!(rep.backup_path.is_none()); // out_path did not exist prior to save
        assert!(rep.bytes_written > 512 * 1024);

        let mut ar = ZipArchive::new(BufReader::new(fs::File::open(&out_path).unwrap())).unwrap();
        let mut media = ar.by_name("word/media/large.bin").unwrap();
        assert_eq!(media.crc32(), orig_crc.0);
        assert_eq!(media.compression(), orig_crc.1);
        let mut read_back = Vec::new();
        media.read_to_end(&mut read_back).unwrap();
        assert_eq!(read_back, large_bin);
        drop(media);
        assert!(ar.by_name("word/styles.xml").is_err());

        // In-place atomic save back onto src_path after reading lazily from src_path.
        let mut pkg_inplace = DocxPackage::open(&src_path).unwrap();
        pkg_inplace.set_part_string("word/styles.xml", "<w:styles><w:docDefaults/></w:styles>");
        let rep_in = pkg_inplace
            .save_atomic(
                &src_path,
                SaveOptions {
                    session_backup: true,
                    strip_quarantine: false,
                    expected_sha256: Some(sha256_file_hex(&src_path).unwrap()),
                },
            )
            .unwrap();
        assert!(rep_in.backup_path.is_some());
        assert_eq!(
            DocxPackage::open(&src_path)
                .unwrap()
                .read_part_bytes("word/media/large.bin")
                .unwrap(),
            large_bin
        );
    }

    #[test]
    fn detects_duplicate_zip_entries_and_reports_part_sizes() {
        let mut raw_bytes = build_sample_docx_bytes(&[
            (
                "word/media/unique.png",
                b"1234567",
                CompressionMethod::Stored,
            ),
            ("word/media/dup.png", b"abc", CompressionMethod::Stored),
            ("word/media/duq.png", b"defg", CompressionMethod::Stored),
            (
                "word/media/slash.png",
                b"12345",
                CompressionMethod::Deflated,
            ),
            (
                "word\\media\\slash.png",
                b"67890",
                CompressionMethod::Deflated,
            ),
        ]);

        // Replace identical-length filename "word/media/duq.png" -> "word/media/dup.png"
        // in both local header and central directory to synthesize an exact duplicate ZIP entry.
        let needle = b"word/media/duq.png";
        let repl = b"word/media/dup.png";
        for i in 0..=raw_bytes.len() - needle.len() {
            if &raw_bytes[i..i + needle.len()] == needle {
                raw_bytes[i..i + needle.len()].copy_from_slice(repl);
            }
        }

        let mut pkg = DocxPackage::from_bytes(raw_bytes).unwrap();
        let dups = pkg.duplicate_zip_entries();
        assert_eq!(
            dups,
            vec![
                ("word/media/dup.png".to_string(), 2),
                ("word/media/slash.png".to_string(), 2),
            ]
        );

        assert_eq!(pkg.part_size("word/media/unique.png").unwrap(), 7);
        pkg.set_part_bytes("word/media/new.bin", vec![9u8; 11]);
        let sizes = pkg.part_sizes().unwrap();
        assert_eq!(sizes.get("word/media/unique.png").copied(), Some(7));
        assert_eq!(sizes.get("word/media/new.bin").copied(), Some(11));

        pkg.remove_part("word/media/dup.png");
        assert_eq!(
            pkg.duplicate_zip_entries(),
            vec![("word/media/slash.png".to_string(), 2)]
        );
    }

    #[test]
    fn save_deduplicates_duplicate_zip_entries() {
        let mut raw_bytes = build_sample_docx_bytes(&[
            (
                "word/media/unique.png",
                b"1234567",
                CompressionMethod::Stored,
            ),
            ("word/media/dup.png", b"first", CompressionMethod::Stored),
            ("word/media/duq.png", b"second", CompressionMethod::Stored),
            (
                "word/media/slash.png",
                b"12345",
                CompressionMethod::Deflated,
            ),
            (
                "word\\media\\slash.png",
                b"67890",
                CompressionMethod::Deflated,
            ),
        ]);

        let needle = b"word/media/duq.png";
        let repl = b"word/media/dup.png";
        for i in 0..=raw_bytes.len() - needle.len() {
            if &raw_bytes[i..i + needle.len()] == needle {
                raw_bytes[i..i + needle.len()].copy_from_slice(repl);
            }
        }

        let pkg = DocxPackage::from_bytes(raw_bytes).unwrap();
        assert!(!pkg.duplicate_zip_entries().is_empty());
        assert_eq!(
            pkg.read_part_bytes("word/media/dup.png").unwrap(),
            b"second"
        );

        let (saved_bytes, _, _) = pkg.save_to_bytes().unwrap();
        let reopened = DocxPackage::from_bytes(saved_bytes).unwrap();
        assert!(
            reopened.duplicate_zip_entries().is_empty(),
            "expected zero duplicate zip entries after save, got: {:?}",
            reopened.duplicate_zip_entries()
        );
        assert_eq!(
            reopened.read_part_bytes("word/media/unique.png").unwrap(),
            b"1234567"
        );
        assert_eq!(
            reopened.read_part_bytes("word/media/dup.png").unwrap(),
            b"second"
        );
        assert_eq!(
            reopened.read_part_bytes("word/media/slash.png").unwrap(),
            b"12345"
        );
    }

    #[test]
    fn zip_bomb_limits_reject_excess_entries_oversized_parts_high_ratio_and_deceptive_streams() {
        // 1. Normal archive passes default limits.
        let valid_bytes = build_sample_docx_bytes(&[(
            "word/styles.xml",
            b"<w:styles/>",
            CompressionMethod::Deflated,
        )]);
        assert!(DocxPackage::from_bytes(valid_bytes.clone()).is_ok());

        // 2. max_entries enforcement (2 entries in valid_bytes > max_entries = 1).
        let err_entries = DocxPackage::from_bytes_with_limits(
            valid_bytes,
            PackageLimits {
                max_entries: 1,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err_entries, PkgError::ZipBombLimitExceeded(_)));

        // 3. max_part_bytes and max_total_uncompressed_bytes enforcement.
        let medium = vec![b'x'; 2048];
        let med_zip = build_sample_docx_bytes(&[
            ("word/a.txt", &medium, CompressionMethod::Stored),
            ("word/b.txt", &medium, CompressionMethod::Stored),
        ]);
        let err_part = DocxPackage::from_bytes_with_limits(
            med_zip.clone(),
            PackageLimits {
                max_part_bytes: 1024,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err_part, PkgError::ZipBombLimitExceeded(_)));

        let err_total = DocxPackage::from_bytes_with_limits(
            med_zip.clone(),
            PackageLimits {
                max_part_bytes: 4096,
                max_total_uncompressed_bytes: 3000,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err_total, PkgError::ZipBombLimitExceeded(_)));

        // 4. High compression ratio (>100:1 on >1 MiB entry) rejected BEFORE decompression by default limits.
        let zeros_2mib = vec![0u8; 2 * 1024 * 1024];
        let bomb_bytes =
            build_sample_docx_bytes(&[("word/bomb.bin", &zeros_2mib, CompressionMethod::Deflated)]);
        let err_ratio = DocxPackage::from_bytes(bomb_bytes.clone()).unwrap_err();
        assert!(matches!(err_ratio, PkgError::ZipBombLimitExceeded(_)));

        // 5. Custom open_with_limits from disk succeeds when explicitly raised.
        let _base_dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_limits_test");
        let base_dir = _base_dir_guard.path().to_path_buf();
        let bomb_path = base_dir.join("high_ratio.docx");
        fs::write(&bomb_path, &bomb_bytes).unwrap();
        assert!(matches!(
            DocxPackage::open(&bomb_path),
            Err(PkgError::ZipBombLimitExceeded(_))
        ));
        let relaxed = DocxPackage::open_with_limits(
            &bomb_path,
            PackageLimits {
                max_compression_ratio: 5000,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(relaxed.part_size("word/bomb.bin").unwrap(), 2 * 1024 * 1024);

        // 6. Deceptive ZIP claiming tiny declared size while decompressing past max_part_bytes
        //    is halted cleanly at max_part_bytes + 1 by bounded streaming read.
        let stream_data = vec![b'Z'; 4099];
        let mut deceptive = build_sample_docx_bytes(&[(
            "word/deceptive.txt",
            &stream_data,
            CompressionMethod::Deflated,
        )]);
        let name = b"word/deceptive.txt";
        let fake_len = 64u32.to_le_bytes();
        let mut patched_lfh = false;
        let mut patched_cd = false;
        for i in 0..deceptive.len().saturating_sub(46 + name.len()) {
            if deceptive[i..i + 4] == [0x50, 0x4b, 0x03, 0x04]
                && deceptive.get(i + 30..i + 30 + name.len()) == Some(name.as_slice())
            {
                assert_eq!(
                    u32::from_le_bytes(deceptive[i + 22..i + 26].try_into().unwrap()),
                    4099
                );
                deceptive[i + 22..i + 26].copy_from_slice(&fake_len);
                patched_lfh = true;
            }
            if deceptive[i..i + 4] == [0x50, 0x4b, 0x01, 0x02]
                && deceptive.get(i + 46..i + 46 + name.len()) == Some(name.as_slice())
            {
                assert_eq!(
                    u32::from_le_bytes(deceptive[i + 24..i + 28].try_into().unwrap()),
                    4099
                );
                deceptive[i + 24..i + 28].copy_from_slice(&fake_len);
                patched_cd = true;
            }
        }
        assert!(patched_lfh && patched_cd);

        let pkg_deceptive = DocxPackage::from_bytes_with_limits(
            deceptive,
            PackageLimits {
                max_part_bytes: 1024,
                ..Default::default()
            },
        )
        .unwrap();
        let err_stream = pkg_deceptive
            .read_part_bytes("word/deceptive.txt")
            .unwrap_err();
        assert!(matches!(err_stream, PkgError::ZipBombLimitExceeded(_)));
    }

    #[test]
    fn zip_slip_and_rels_traversal_guards_reject_unsafe_paths() {
        // 1. validate_part_name rejects traversal, NUL, control chars, backslashes, drive colons, `.`, empty.
        assert_eq!(
            validate_part_name("/word/document.xml").unwrap(),
            "word/document.xml"
        );
        assert_eq!(validate_part_name("_rels/.rels").unwrap(), "_rels/.rels");
        for bad in [
            "../../etc/passwd",
            "/../../etc/passwd",
            "word/../secret.xml",
            "word/./document.xml",
            "word/doc\0.xml",
            "word/\x07doc.xml",
            r"C:\evil.xml",
            "C:evil.xml",
            r"word\evil.xml",
            "",
            "   ",
            "/",
            "word/",
            "word//document.xml",
        ] {
            assert!(
                matches!(validate_part_name(bad), Err(PkgError::InvalidPartName(_))),
                "expected InvalidPartName for '{bad}'"
            );
        }

        // 2. DocxPackage::from_bytes rejects traversal / colon / NUL ZIP entries on open.
        for evil_entry in [
            "../../etc/passwd",
            r"C:\evil.xml",
            "word/\x01bad.xml",
            "word/./dot.xml",
        ] {
            let evil_zip =
                build_sample_docx_bytes(&[(evil_entry, b"pwn", CompressionMethod::Stored)]);
            assert!(
                matches!(
                    DocxPackage::from_bytes(evil_zip),
                    Err(PkgError::InvalidPartName(_))
                ),
                "expected open to reject evil ZIP entry '{evil_entry}'"
            );
        }

        // 3. read_part_bytes / read_part_string / try_set_part_bytes reject unsafe part names.
        let src = build_sample_docx_bytes(&[]);
        let mut pkg = DocxPackage::from_bytes(src).unwrap();
        assert!(matches!(
            pkg.read_part_bytes("../../etc/passwd"),
            Err(PkgError::InvalidPartName(_))
        ));
        assert!(matches!(
            pkg.read_part_string(r"C:\evil.xml"),
            Err(PkgError::InvalidPartName(_))
        ));
        assert!(matches!(
            pkg.try_set_part_bytes("../../etc/passwd", b"x".to_vec()),
            Err(PkgError::InvalidPartName(_))
        ));
        assert!(matches!(
            pkg.try_set_part_string("word/doc\0.xml", "<x/>"),
            Err(PkgError::InvalidPartName(_))
        ));
        pkg.set_part_string("../../etc/passwd", "ignored");
        assert!(!pkg.has_part("../../etc/passwd"));

        // 4. resolve_rel_target_checked resolves valid relative/root targets and rejects root escapes.
        assert_eq!(
            resolve_rel_target_checked("_rels/.rels", "word/document.xml").unwrap(),
            "word/document.xml"
        );
        assert_eq!(
            resolve_rel_target_checked("word/_rels/document.xml.rels", "media/image1.png").unwrap(),
            "word/media/image1.png"
        );
        assert_eq!(
            resolve_rel_target_checked("word/_rels/document.xml.rels", "../customXml/item1.xml")
                .unwrap(),
            "customXml/item1.xml"
        );
        assert_eq!(
            resolve_rel_target_checked("word/_rels/document.xml.rels", "/word/styles.xml").unwrap(),
            "word/styles.xml"
        );
        for escaping in [
            "../../../secret.txt",
            "../../secret.txt",
            "media/../../../secret.txt",
            r"C:\evil.xml",
            "word/\0evil.xml",
            "..",
            ".",
            "",
        ] {
            assert!(
                matches!(
                    resolve_rel_target_checked("word/_rels/document.xml.rels", escaping),
                    Err(PkgError::InvalidPartName(_))
                ),
                "expected escaping target '{escaping}' to fail"
            );
        }
        assert!(matches!(
            resolve_rel_target_checked("_rels/.rels", "../secret.txt"),
            Err(PkgError::InvalidPartName(_))
        ));
    }

    #[test]
    fn stores_precompressed_media_and_deflates_xml_with_crc_integrity() {
        for media in [
            "word/media/image1.png",
            "word/media/PHOTO.JPG",
            "word/media/figure.jpeg",
            "word/media/chart.WebP",
            "word/media/anim.gif",
            "word/media/snap.HEIC",
            "word/media/clip.mp4",
            "word/media/audio.m4a",
            "word/media/voice.mp3",
            "word/fonts/body.woff2",
            "word/media/pic.avif",
        ] {
            assert_eq!(
                compression_for_part(media),
                CompressionMethod::Stored,
                "expected Stored for {media}"
            );
        }

        for deflated in [
            "word/document.xml",
            "word/_rels/document.xml.rels",
            "[Content_Types].xml",
            "word/media/vector.svg",
            "word/dir.png/styles.xml",
            "word/media/noext",
        ] {
            assert_eq!(
                compression_for_part(deflated),
                CompressionMethod::Deflated,
                "expected Deflated for {deflated}"
            );
        }

        let untouched_png = vec![0x89, 0x50, 0x4E, 0x47, 10, 20, 30, 40];
        let old_png = vec![0x89, 0x50, 0x4E, 0x47, 99, 98, 97];
        let src_bytes = build_sample_docx_bytes(&[
            (
                "word/media/untouched.png",
                &untouched_png,
                CompressionMethod::Stored,
            ),
            (
                "word/media/replaced.png",
                &old_png,
                CompressionMethod::Deflated,
            ),
        ]);
        let orig_crc = {
            let mut ar = ZipArchive::new(Cursor::new(&src_bytes)).unwrap();
            ar.by_name("word/media/untouched.png").unwrap().crc32()
        };

        let mut pkg = DocxPackage::from_bytes(src_bytes).unwrap();
        let new_png = vec![0x89, 0x50, 0x4E, 0x47, 1, 2, 3, 4, 5];
        let replaced_png = vec![0x89, 0x50, 0x4E, 0x47, 5, 4, 3, 2, 1];
        let new_jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 9, 8, 7, 6];
        let new_woff2 = vec![0x77, 0x4F, 0x46, 0x32, 11, 22, 33];
        let svg_bytes = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec();
        pkg.set_part_bytes("word/media/added.png", new_png.clone());
        pkg.set_part_bytes("word/media/replaced.png", replaced_png.clone());
        pkg.set_part_bytes("word/media/photo.JPG", new_jpg.clone());
        pkg.set_part_bytes("word/fonts/font.woff2", new_woff2.clone());
        pkg.set_part_bytes("word/media/vector.svg", svg_bytes.clone());
        pkg.set_part_string(
            "word/document.xml",
            "<w:document><w:body><w:p><w:r><w:t>ok</w:t></w:r></w:p></w:body></w:document>",
        );

        let (out_bytes, raw_copied, rewritten) = pkg.save_to_bytes().unwrap();
        assert_eq!(raw_copied, 1);
        assert_eq!(rewritten, 6);

        let mut ar = ZipArchive::new(Cursor::new(&out_bytes)).unwrap();
        assert_eq!(
            ar.by_name("word/document.xml").unwrap().compression(),
            CompressionMethod::Deflated
        );
        assert_eq!(
            ar.by_name("word/media/vector.svg").unwrap().compression(),
            CompressionMethod::Deflated
        );
        for (part, expected) in [
            ("word/media/added.png", new_png.as_slice()),
            ("word/media/replaced.png", replaced_png.as_slice()),
            ("word/media/photo.JPG", new_jpg.as_slice()),
            ("word/fonts/font.woff2", new_woff2.as_slice()),
            ("word/media/untouched.png", untouched_png.as_slice()),
        ] {
            let mut f = ar.by_name(part).unwrap();
            assert_eq!(f.compression(), CompressionMethod::Stored, "part {part}");
            let mut got = Vec::new();
            f.read_to_end(&mut got).unwrap();
            assert_eq!(got, expected, "payload mismatch for {part}");
        }
        assert_eq!(
            ar.by_name("word/media/untouched.png").unwrap().crc32(),
            orig_crc
        );

        // Verify save_atomic preserves Stored vs Deflated on disk too
        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_stored");
        let dir = _dir_guard.path().to_path_buf();
        let dest = dir.join("out.docx");
        pkg.save_atomic(
            &dest,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();
        let file = fs::File::open(&dest).unwrap();
        let mut disk_ar = ZipArchive::new(BufReader::new(file)).unwrap();
        assert_eq!(
            disk_ar
                .by_name("word/media/added.png")
                .unwrap()
                .compression(),
            CompressionMethod::Stored
        );
        assert_eq!(
            disk_ar.by_name("word/document.xml").unwrap().compression(),
            CompressionMethod::Deflated
        );
    }

    #[test]
    fn read_parts_batch_handles_present_modified_removed_missing_duplicates_and_invalid() {
        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_batch");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("batch.docx");

        let raw = build_sample_docx_bytes(&[
            (
                "word/styles.xml",
                b"<w:styles/>",
                CompressionMethod::Deflated,
            ),
            (
                "word/settings.xml",
                b"<w:settings/>",
                CompressionMethod::Deflated,
            ),
            (
                "word/comments.xml",
                b"<w:comments/>",
                CompressionMethod::Deflated,
            ),
            ("word/old.xml", b"<w:old/>", CompressionMethod::Deflated),
        ]);
        fs::write(&path, &raw).unwrap();

        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string("word/styles.xml", "<w:styles edited=\"1\"/>");
        pkg.set_part_string("word/added.xml", "<w:added/>");
        pkg.remove_part("word/old.xml");

        let batch = pkg
            .read_parts_batch_strings(&[
                "word/document.xml",
                "/word/document.xml",
                "word/styles.xml",
                "word/settings.xml",
                "word/comments.xml",
                "word/added.xml",
                "word/old.xml",
                "word/missing.xml",
            ])
            .unwrap();

        assert_eq!(batch.len(), 5);
        assert_eq!(
            batch.get("word/document.xml").unwrap(),
            &pkg.read_part_string("word/document.xml").unwrap()
        );
        assert_eq!(
            batch.get("word/styles.xml").unwrap(),
            "<w:styles edited=\"1\"/>"
        );
        assert_eq!(batch.get("word/settings.xml").unwrap(), "<w:settings/>");
        assert_eq!(batch.get("word/comments.xml").unwrap(), "<w:comments/>");
        assert_eq!(batch.get("word/added.xml").unwrap(), "<w:added/>");
        assert!(!batch.contains_key("word/old.xml"));
        assert!(!batch.contains_key("word/missing.xml"));

        let err = pkg
            .read_parts_batch(&["word/document.xml", "../../etc/passwd"])
            .unwrap_err();
        assert!(matches!(err, PkgError::InvalidPartName(_)));

        // Verify bytes-backed package parity as well.
        let mem_pkg = DocxPackage::from_bytes(raw).unwrap();
        let mem_batch = mem_pkg
            .read_parts_batch(&["word/styles.xml", "word/settings.xml", "word/missing.xml"])
            .unwrap();
        assert_eq!(mem_batch.get("word/styles.xml").unwrap(), b"<w:styles/>");
        assert_eq!(
            mem_batch.get("word/settings.xml").unwrap(),
            b"<w:settings/>"
        );
        assert!(!mem_batch.contains_key("word/missing.xml"));
    }

    #[test]
    fn decodes_utf8_bom_and_utf16_le_be_xml_parts_cleanly() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>实验样本 α±1℃</w:t></w:r></w:p></w:body></w:document>"#;

        // 1. Plain UTF-8 fast path.
        assert_eq!(
            decode_xml_bytes_to_string("word/document.xml", xml.as_bytes().to_vec()).unwrap(),
            xml
        );

        // 2. UTF-8 with BOM stripped cleanly.
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(xml.as_bytes());
        assert_eq!(
            decode_xml_bytes_to_string("word/document.xml", utf8_bom.clone()).unwrap(),
            xml
        );

        // 3. UTF-16LE with BOM.
        let mut utf16_le = vec![0xFF, 0xFE];
        for unit in xml.encode_utf16() {
            utf16_le.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(
            decode_xml_bytes_to_string("word/document.xml", utf16_le.clone()).unwrap(),
            xml
        );

        // 4. UTF-16BE with BOM.
        let mut utf16_be = vec![0xFE, 0xFF];
        for unit in xml.encode_utf16() {
            utf16_be.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(
            decode_xml_bytes_to_string("word/document.xml", utf16_be.clone()).unwrap(),
            xml
        );

        // 5. Wire into DocxPackage::read_part_string and read_parts_batch_strings.
        let base = build_scaffold_bytes(&NewDocOptions::default()).unwrap();
        let mut pkg = DocxPackage::from_bytes(base).unwrap();
        pkg.try_set_part_bytes("word/document.xml", utf16_le)
            .unwrap();
        pkg.try_set_part_bytes("word/styles.xml", utf8_bom).unwrap();
        pkg.try_set_part_bytes("word/settings.xml", utf16_be)
            .unwrap();

        assert_eq!(pkg.read_part_string("word/document.xml").unwrap(), xml);
        let batch = pkg
            .read_parts_batch_strings(&[
                "word/document.xml",
                "word/styles.xml",
                "word/settings.xml",
            ])
            .unwrap();
        assert_eq!(batch.get("word/document.xml").unwrap(), xml);
        assert_eq!(batch.get("word/styles.xml").unwrap(), xml);
        assert_eq!(batch.get("word/settings.xml").unwrap(), xml);

        // 6. Odd byte tail and unpaired surrogate fail cleanly with PkgError::Encoding.
        let err_odd =
            decode_xml_bytes_to_string("word/bad.xml", vec![0xFF, 0xFE, 0x41, 0x00, 0x42])
                .unwrap_err();
        assert!(matches!(err_odd, PkgError::Encoding { .. }));

        let err_surr =
            decode_xml_bytes_to_string("word/bad.xml", vec![0xFF, 0xFE, 0x00, 0xD8]).unwrap_err();
        assert!(matches!(err_surr, PkgError::Encoding { .. }));
    }

    #[test]
    fn reuses_original_order_when_no_verbatim_duplicates_and_catches_backslash_duplicates() {
        let raw_bytes = build_sample_docx_bytes(&[
            (
                "word/media/slash.png",
                b"12345",
                CompressionMethod::Deflated,
            ),
            (
                "word\\media\\slash.png",
                b"67890",
                CompressionMethod::Deflated,
            ),
        ]);

        let mem_pkg = DocxPackage::from_bytes(raw_bytes.clone()).unwrap();
        assert!(
            mem_pkg.raw_entry_names.is_none(),
            "expected original_order reuse when archive has no verbatim duplicate names"
        );
        assert_eq!(
            mem_pkg.duplicate_zip_entries(),
            vec![("word/media/slash.png".to_string(), 2)]
        );

        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_reuse");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("backslash_dup.docx");
        fs::write(&path, &raw_bytes).unwrap();

        let disk_pkg = DocxPackage::open(&path).unwrap();
        assert!(disk_pkg.raw_entry_names.is_none());
        assert_eq!(
            disk_pkg.duplicate_zip_entries(),
            vec![("word/media/slash.png".to_string(), 2)]
        );
    }

    #[test]
    fn verbatim_duplicate_entries_trigger_raw_cd_fallback_in_open_and_from_bytes() {
        let mut raw_bytes = build_sample_docx_bytes(&[
            ("word/media/dup.png", b"abc", CompressionMethod::Stored),
            ("word/media/duq.png", b"defg", CompressionMethod::Stored),
        ]);
        let needle = b"word/media/duq.png";
        let repl = b"word/media/dup.png";
        for i in 0..=raw_bytes.len() - needle.len() {
            if &raw_bytes[i..i + needle.len()] == needle {
                raw_bytes[i..i + needle.len()].copy_from_slice(repl);
            }
        }

        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_verbatim");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("verbatim_dup.docx");
        fs::write(&path, &raw_bytes).unwrap();

        let disk_pkg = DocxPackage::open(&path).unwrap();
        assert!(
            disk_pkg.raw_entry_names.is_some(),
            "expected raw CD fallback when archive reports duplicate names"
        );
        assert_eq!(
            disk_pkg.duplicate_zip_entries(),
            vec![("word/media/dup.png".to_string(), 2)]
        );
    }

    #[test]
    fn eocd_preflight_rejects_oversized_cd_and_entry_counts_including_zip64() {
        let base = build_sample_docx_bytes(&[]);
        let eocd_off = base.len() - 22;
        assert_eq!(&base[eocd_off..eocd_off + 4], &[0x50, 0x4b, 0x05, 0x06]);

        // 1. EOCD declared entry count > max_entries rejected by preflight (bytes & disk).
        let mut excess_entries = base.clone();
        excess_entries[eocd_off + 10..eocd_off + 12].copy_from_slice(&500u16.to_le_bytes());
        let err_count = DocxPackage::from_bytes_with_limits(
            excess_entries.clone(),
            PackageLimits {
                max_entries: 100,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err_count, PkgError::ZipBombLimitExceeded(_)));

        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_eocd");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("excess_entries.docx");
        fs::write(&path, &excess_entries).unwrap();
        let err_disk = DocxPackage::open_with_limits(
            &path,
            PackageLimits {
                max_entries: 100,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err_disk, PkgError::ZipBombLimitExceeded(_)));

        // 2. EOCD declared cd_size > max_cd_bytes_for_limits rejected by preflight.
        let mut excess_cd = base.clone();
        excess_cd[eocd_off + 12..eocd_off + 16]
            .copy_from_slice(&(2 * 1024 * 1024u32).to_le_bytes());
        let err_cd = DocxPackage::from_bytes_with_limits(
            excess_cd,
            PackageLimits {
                max_entries: 10,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err_cd, PkgError::ZipBombLimitExceeded(_)));

        // 3. ZIP64 EOCD sentinel + locator + 64-bit entry_count / cd_size rejected by preflight.
        let build_zip64 = |z64_entries: u64, z64_cd_size: u64| -> Vec<u8> {
            let mut out = Vec::new();
            let z64_off = out.len() as u64;
            let mut z64 = [0u8; 56];
            z64[0..4].copy_from_slice(&[0x50, 0x4b, 0x06, 0x06]);
            z64[4..12].copy_from_slice(&44u64.to_le_bytes());
            z64[24..32].copy_from_slice(&z64_entries.to_le_bytes());
            z64[32..40].copy_from_slice(&z64_entries.to_le_bytes());
            z64[40..48].copy_from_slice(&z64_cd_size.to_le_bytes());
            z64[48..56].copy_from_slice(&0u64.to_le_bytes());
            out.extend_from_slice(&z64);

            let mut loc = [0u8; 20];
            loc[0..4].copy_from_slice(&[0x50, 0x4b, 0x06, 0x07]);
            loc[8..16].copy_from_slice(&z64_off.to_le_bytes());
            loc[16..20].copy_from_slice(&1u32.to_le_bytes());
            out.extend_from_slice(&loc);

            let mut eocd = [0u8; 22];
            eocd[0..4].copy_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
            eocd[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
            eocd[10..12].copy_from_slice(&u16::MAX.to_le_bytes());
            eocd[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
            eocd[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
            out.extend_from_slice(&eocd);
            out
        };

        let z64_many_entries = build_zip64(100_000, 128);
        assert!(matches!(
            DocxPackage::from_bytes(z64_many_entries),
            Err(PkgError::ZipBombLimitExceeded(_))
        ));

        let z64_huge_cd = build_zip64(10, 64 * 1024 * 1024);
        assert!(matches!(
            DocxPackage::from_bytes(z64_huge_cd),
            Err(PkgError::ZipBombLimitExceeded(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn save_atomic_with_session_backup_on_readonly_dest_leaks_zero_tmp_files() {
        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_ro_backup");
        let dir = _dir_guard.path().to_path_buf();

        let dest = dir.join("readonly.docx");
        let zip_bytes = build_sample_docx_bytes(&[]);
        fs::write(&dest, &zip_bytes).unwrap();
        let original = fs::read(&dest).unwrap();

        let mut perms = fs::metadata(&dest).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&dest, perms).unwrap();

        let mut pkg = DocxPackage::open(&dest).unwrap();
        pkg.set_part_string("word/document.xml", "<w:document><w:body/></w:document>");
        let res = pkg.save_atomic(
            &dest,
            SaveOptions {
                session_backup: true,
                ..Default::default()
            },
        );
        assert!(
            matches!(res, Err(PkgError::Io(_))),
            "expected Io error saving onto read-only target, got {res:?}"
        );
        assert_eq!(fs::read(&dest).unwrap(), original);

        let leftover_tmps: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".wordx.tmp"))
            .collect();
        assert!(
            leftover_tmps.is_empty(),
            "leaked .wordx.tmp files: {leftover_tmps:?}"
        );

        let mut rw_perms = fs::metadata(&dest).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        rw_perms.set_readonly(false);
        let _ = fs::set_permissions(&dest, rw_perms);
    }

    #[test]
    fn zero_touch_short_circuit_skips_unchanged_in_place_save_but_preserves_dedup_and_cross_path() {
        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_zero_touch");
        let dir = _dir_guard.path().to_path_buf();

        let target = dir.join("paper.docx");
        let v1 = build_sample_docx_bytes(&[("word/tag.txt", b"v1", CompressionMethod::Stored)]);
        fs::write(&target, &v1).unwrap();
        let mtime_before = fs::metadata(&target).unwrap().modified().unwrap();

        // 1. Unmodified in-place save short-circuits with zero disk writes.
        let mut pkg = DocxPackage::open(&target).unwrap();
        assert!(!pkg.has_effective_changes().unwrap());
        let rep0 = pkg.save_atomic(&target, SaveOptions::default()).unwrap();
        assert_eq!(rep0.bytes_written, 0);
        assert!(rep0.backup_path.is_none());
        assert!(!session_backup_path(&target).exists());
        assert_eq!(
            fs::metadata(&target).unwrap().modified().unwrap(),
            mtime_before
        );

        // 2. Setting a part to byte-identical contents also short-circuits.
        pkg.set_part_bytes("word/tag.txt", b"v1".to_vec());
        assert!(!pkg.has_effective_changes().unwrap());
        let rep_same = pkg.save_atomic(&target, SaveOptions::default()).unwrap();
        assert_eq!(rep_same.bytes_written, 0);
        assert!(rep_same.backup_path.is_none());
        assert!(!session_backup_path(&target).exists());

        // 2b. Same-length different bytes and different-length bytes both detect effective changes.
        pkg.set_part_bytes("word/tag.txt", b"v2".to_vec());
        assert!(pkg.has_effective_changes().unwrap());
        pkg.set_part_bytes("word/tag.txt", b"v2-longer".to_vec());
        assert!(pkg.has_effective_changes().unwrap());
        pkg.set_part_bytes("word/tag.txt", b"v1".to_vec());
        assert!(!pkg.has_effective_changes().unwrap());

        // 3. Saving an unmodified package to a DIFFERENT path writes the new file normally.
        let other_out = dir.join("copy.docx");
        let rep_other = pkg.save_atomic(&other_out, SaveOptions::default()).unwrap();
        assert!(rep_other.bytes_written > 0);
        assert!(other_out.exists());

        // 4. Duplicate ZIP entries trigger rewrite & deduplication even without part mutations.
        let dup_target = dir.join("dup.docx");
        let dup_bytes = build_sample_docx_bytes(&[
            ("word/dup.txt", b"first", CompressionMethod::Stored),
            (r"word\dup.txt", b"second", CompressionMethod::Stored),
        ]);
        fs::write(&dup_target, &dup_bytes).unwrap();
        let pkg_dup = DocxPackage::open(&dup_target).unwrap();
        assert!(pkg_dup.has_effective_changes().unwrap());
        let rep_dup = pkg_dup
            .save_atomic(&dup_target, SaveOptions::default())
            .unwrap();
        assert!(rep_dup.bytes_written > 0);
        assert!(rep_dup.backup_path.is_some());
        assert!(
            DocxPackage::open(&dup_target)
                .unwrap()
                .duplicate_zip_entries()
                .is_empty()
        );
    }

    #[test]
    fn modified_part_names_returns_sorted_active_keys_only() {
        let bytes = build_sample_docx_bytes(&[(
            "word/settings.xml",
            b"<w:settings/>",
            CompressionMethod::Deflated,
        )]);
        let mut pkg = DocxPackage::from_bytes(bytes).unwrap();
        assert!(pkg.modified_part_names().is_empty());

        pkg.set_part_string("word/styles.xml", "<w:styles/>");
        pkg.set_part_string("word/document.xml", "<w:document><w:body/></w:document>");
        pkg.set_part_string("word/header1.xml", "<w:hdr/>");
        pkg.remove_part("word/header1.xml");

        assert_eq!(
            pkg.modified_part_names(),
            vec!["word/document.xml", "word/styles.xml"]
        );
    }

    #[test]
    fn sha256_bytes_hex_and_reader_hex_match_nist_vectors_and_multi_chunk_boundaries() {
        struct FlakyReader<'a> {
            data: &'a [u8],
            pos: usize,
            interrupted_once: bool,
        }

        impl Read for FlakyReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self.interrupted_once {
                    self.interrupted_once = true;
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "retry",
                    ));
                }
                if self.pos >= self.data.len() {
                    return Ok(0);
                }
                let take = buf.len().min(37).min(self.data.len() - self.pos);
                buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
                self.pos += take;
                Ok(take)
            }
        }

        assert_eq!(
            sha256_bytes_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let mut empty = Cursor::new(b"");
        assert_eq!(
            sha256_reader_hex(&mut empty).unwrap(),
            sha256_bytes_hex(b"")
        );

        let payload: Vec<u8> = (0..(135 * 1024 + 29))
            .map(|i| ((i * 17 + 3) % 251) as u8)
            .collect();
        let mut flaky = FlakyReader {
            data: &payload,
            pos: 0,
            interrupted_once: false,
        };
        assert_eq!(
            sha256_reader_hex(&mut flaky).unwrap(),
            sha256_bytes_hex(&payload)
        );
    }

    #[test]
    fn save_atomic_reports_sha256_before_and_after_for_new_overwrite_and_zero_touch() {
        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_save_sha");
        let dir = _dir_guard.path().to_path_buf();

        // 1. Brand-new destination -> sha256_before is None, sha256_after matches disk.
        let new_dest = dir.join("brand_new.docx");
        let v1_bytes =
            build_sample_docx_bytes(&[("word/tag.txt", b"v1", CompressionMethod::Stored)]);
        let pkg_new = DocxPackage::from_bytes(v1_bytes).unwrap();
        let rep_new = pkg_new
            .save_atomic(
                &new_dest,
                SaveOptions {
                    session_backup: true,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        assert_eq!(rep_new.sha256_before, None);
        assert_eq!(rep_new.sha256_after, sha256_file_hex(&new_dest).unwrap());
        assert_eq!(rep_new.sha256_after.len(), 64);

        // 2. Zero-touch in-place short-circuit -> bytes_written == 0 and sha256_after == sha256_before.
        let pre_hash = sha256_file_hex(&new_dest).unwrap();
        let pkg_unchanged = DocxPackage::open(&new_dest).unwrap();
        let rep_noop = pkg_unchanged
            .save_atomic(
                &new_dest,
                SaveOptions {
                    session_backup: true,
                    strip_quarantine: false,
                    expected_sha256: Some(pre_hash.clone()),
                },
            )
            .unwrap();
        assert_eq!(rep_noop.bytes_written, 0);
        assert_eq!(rep_noop.sha256_before.as_deref(), Some(pre_hash.as_str()));
        assert_eq!(
            rep_noop.sha256_after,
            rep_noop.sha256_before.clone().unwrap()
        );

        // 3. Overwrite existing target -> sha256_before matches pre-save, sha256_after matches post-save.
        let mut pkg_edit = DocxPackage::open(&new_dest).unwrap();
        pkg_edit.set_part_bytes("word/tag.txt", b"v2-updated".to_vec());
        let rep_edit = pkg_edit
            .save_atomic(
                &new_dest,
                SaveOptions {
                    session_backup: true,
                    strip_quarantine: false,
                    expected_sha256: Some(pre_hash.clone()),
                },
            )
            .unwrap();
        let post_hash = sha256_file_hex(&new_dest).unwrap();
        assert_eq!(rep_edit.sha256_before.as_deref(), Some(pre_hash.as_str()));
        assert_eq!(rep_edit.sha256_after, post_hash);
        assert_ne!(rep_edit.sha256_after, pre_hash);
    }

    #[test]
    fn encrypted_ole2_header_returns_encrypted_package_error() {
        let mut ole2 = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
        ole2.extend_from_slice(&[0u8; 512]);
        assert!(matches!(
            DocxPackage::from_bytes(ole2.clone()),
            Err(PkgError::EncryptedPackage)
        ));

        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_ole2_test");
        let enc_path = _dir_guard.path().join("encrypted.docx");
        fs::write(&enc_path, &ole2).unwrap();
        assert!(matches!(
            DocxPackage::open(&enc_path),
            Err(PkgError::EncryptedPackage)
        ));
        assert!(matches!(
            validate_docx_reader(Cursor::new(&ole2), &PackageLimits::default()),
            Err(PkgError::EncryptedPackage)
        ));
        // Short non-ZIP input (< 8 bytes) falls through without failing header probe as EncryptedPackage.
        assert!(!matches!(
            DocxPackage::from_bytes(b"abc".to_vec()),
            Err(PkgError::EncryptedPackage)
        ));
    }

    #[test]
    fn detects_case_colliding_zip_entries_and_reads_prefixes_batch() {
        let mut pkg = DocxPackage::from_bytes(build_sample_docx_bytes(&[
            (
                "word/media/Image1.png",
                b"\x89PNG\r\n\x1a\nPAYLOAD_A",
                CompressionMethod::Stored,
            ),
            (
                "word/media/image1.png",
                b"\x89PNG\r\n\x1a\nPAYLOAD_B",
                CompressionMethod::Deflated,
            ),
            (
                "word/media/unique.png",
                b"\x89PNG\r\n\x1a\nLONG_TRAILING_DATA",
                CompressionMethod::Stored,
            ),
        ]))
        .unwrap();

        assert!(pkg.duplicate_zip_entries().is_empty());
        assert_eq!(
            pkg.case_colliding_zip_entries(),
            vec![vec![
                "word/media/Image1.png".to_string(),
                "word/media/image1.png".to_string(),
            ]]
        );

        let prefixes = pkg
            .read_part_prefixes_batch(&["word/media/Image1.png", "word/media/unique.png"], 8)
            .unwrap();
        assert_eq!(
            prefixes.get("word/media/Image1.png").map(Vec::as_slice),
            Some(&b"\x89PNG\r\n\x1a\n"[..])
        );
        assert_eq!(
            prefixes.get("word/media/unique.png").map(Vec::as_slice),
            Some(&b"\x89PNG\r\n\x1a\n"[..])
        );

        pkg.remove_part("word/media/Image1.png");
        assert!(pkg.case_colliding_zip_entries().is_empty());
    }

    fn test_crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn build_minimal_cfb_v3(stream_names: &[&str]) -> Vec<u8> {
        let mut out = vec![0xFFu8; 512 * 3];
        // Header (512 bytes)
        let hdr = &mut out[0..512];
        hdr.fill(0);
        hdr[0..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        hdr[24..26].copy_from_slice(&0x003Eu16.to_le_bytes());
        hdr[26..28].copy_from_slice(&0x0003u16.to_le_bytes());
        hdr[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes());
        hdr[30..32].copy_from_slice(&9u16.to_le_bytes());
        hdr[44..48].copy_from_slice(&1u32.to_le_bytes()); // num FAT sectors
        hdr[48..52].copy_from_slice(&1u32.to_le_bytes()); // first dir sector = 1
        hdr[56..60].copy_from_slice(&4096u32.to_le_bytes());
        hdr[60..64].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
        hdr[68..72].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
        hdr[76..80].copy_from_slice(&0u32.to_le_bytes()); // DIFAT[0] = sector 0
        for slot in (80..512).step_by(4) {
            hdr[slot..slot + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        }

        // Sector 0: FAT
        let fat = &mut out[512..1024];
        fat[0..4].copy_from_slice(&0xFFFF_FFFDu32.to_le_bytes()); // FATSECT
        fat[4..8].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes()); // ENDOFCHAIN

        // Sector 1: Directory entries (up to 4 x 128 bytes)
        let dir = &mut out[1024..1536];
        dir.fill(0);
        let write_dir_entry = |slot: &mut [u8], name: &str, obj_type: u8| {
            let utf16: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            for (idx, unit) in utf16.iter().enumerate() {
                slot[idx * 2..idx * 2 + 2].copy_from_slice(&unit.to_le_bytes());
            }
            slot[64..66].copy_from_slice(&((utf16.len() * 2) as u16).to_le_bytes());
            slot[66] = obj_type;
            slot[68..72].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            slot[72..76].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            slot[76..80].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            slot[116..120].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
        };
        write_dir_entry(&mut dir[0..128], "Root Entry", 5);
        for (idx, name) in stream_names.iter().take(3).enumerate() {
            let off = (idx + 1) * 128;
            write_dir_entry(&mut dir[off..off + 128], name, 2);
        }
        out
    }

    #[test]
    fn issue_420_directory_entries_and_double_slashes_excluded_and_rejected() {
        // 1. validate_archive_entry_name must reject double slashes even for directory entries.
        assert!(matches!(
            validate_archive_entry_name("word/media//", true),
            Err(PkgError::InvalidPartName(_))
        ));
        assert!(matches!(
            validate_archive_entry_name("word//media/", true),
            Err(PkgError::InvalidPartName(_))
        ));
        assert_eq!(
            validate_archive_entry_name("word/media/", true).unwrap(),
            "word/media/"
        );

        // 2. Directory entries (word/media/ and dir-mode without trailing slash) must be excluded
        //    from part_names(), part_sizes(), has_part(), and consistent with part_size() /
        //    read_part_bytes() / read_parts_batch() / read_part_prefixes_batch().
        let mut buf = Cursor::new(Vec::new());
        {
            #[allow(clippy::disallowed_methods)]
            let mut w = ZipWriter::new(&mut buf);
            let deflated =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            let dir_opts = SimpleFileOptions::default().unix_permissions(0o755);
            w.add_directory("word/media/", dir_opts).unwrap();
            w.start_file("word/document.xml", deflated).unwrap();
            w.write_all(b"<w:document><w:body/></w:document>").unwrap();
            w.start_file(
                "word/media/image1.png",
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
            )
            .unwrap();
            w.write_all(b"\x89PNG\r\n\x1a\nDATA").unwrap();
            w.finish().unwrap();
        }
        let zip_bytes = buf.into_inner();
        let pkg = DocxPackage::from_bytes(zip_bytes).unwrap();

        let names = pkg.part_names();
        assert!(!names.iter().any(|n| n == "word/media/"));
        assert_eq!(names, vec!["word/document.xml", "word/media/image1.png"]);

        let sizes = pkg.part_sizes().unwrap();
        assert!(!sizes.contains_key("word/media/"));
        assert_eq!(sizes.get("word/media/image1.png").copied(), Some(12));

        assert!(!pkg.has_part("word/media/"));
        assert!(matches!(
            pkg.part_size("word/media/"),
            Err(PkgError::InvalidPartName(_))
        ));
        assert!(matches!(
            pkg.read_part_prefixes_batch(&["word/media/"], 8),
            Err(PkgError::InvalidPartName(_))
        ));
        let media_names: Vec<&str> = sizes
            .keys()
            .filter(|k| k.starts_with("word/media/"))
            .map(String::as_str)
            .collect();
        let prefixes = pkg.read_part_prefixes_batch(&media_names, 8).unwrap();
        assert_eq!(prefixes.len(), 1);
        assert_eq!(
            prefixes.get("word/media/image1.png").map(Vec::as_slice),
            Some(&b"\x89PNG\r\n\x1a\n"[..])
        );
        assert!(!pkg.has_effective_changes().unwrap());

        // Preserves directory entry on save.
        let (saved, _, _) = pkg.save_to_bytes().unwrap();
        let ar = ZipArchive::new(Cursor::new(&saved)).unwrap();
        assert!(
            ar.file_names()
                .any(|n| n.as_deref().ok() == Some("word/media/"))
        );
    }

    #[test]
    fn issue_420_leading_slash_normalization_shadowing_and_backslash_dir_mode() {
        // 1. Single leading-slash entry (/word/document.xml) must be normalized on save.
        let leading_only = build_sample_docx_bytes(&[(
            "/word/styles.xml",
            b"<w:styles/>",
            CompressionMethod::Deflated,
        )]);
        let pkg_lead = DocxPackage::from_bytes(leading_only).unwrap();
        assert!(pkg_lead.has_effective_changes().unwrap());
        let (out_lead, _, _) = pkg_lead.save_to_bytes().unwrap();
        let ar_lead = ZipArchive::new(Cursor::new(&out_lead)).unwrap();
        assert!(
            ar_lead
                .file_names()
                .any(|n| n.as_deref().ok() == Some("word/styles.xml"))
        );
        assert!(
            !ar_lead
                .file_names()
                .any(|n| n.map(|s| s.starts_with('/')).unwrap_or(false))
        );

        // 2. Leading-slash /word/document.xml must NOT shadow valid word/document.xml.
        let mut buf = Cursor::new(Vec::new());
        {
            #[allow(clippy::disallowed_methods)]
            let mut w = ZipWriter::new(&mut buf);
            let deflated =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            w.start_file("/word/document.xml", deflated).unwrap();
            w.write_all(b"<w:document>SHADOW</w:document>").unwrap();
            w.start_file("word/document.xml", deflated).unwrap();
            w.write_all(b"<w:document>VALID</w:document>").unwrap();
            w.add_directory(
                r"sub\",
                SimpleFileOptions::default().unix_permissions(0o755),
            )
            .unwrap();
            w.finish().unwrap();
        }
        let pkg_shadow = DocxPackage::from_bytes(buf.into_inner()).unwrap();
        assert_eq!(
            pkg_shadow.read_part_string("word/document.xml").unwrap(),
            "<w:document>VALID</w:document>"
        );
        let (out_shadow, _, _) = pkg_shadow.save_to_bytes().unwrap();
        let mut ar_shadow = ZipArchive::new(Cursor::new(&out_shadow)).unwrap();
        assert!(!ar_shadow.file_names().any(|n| {
            n.map(|s| s.starts_with('/') || s.contains('\\'))
                .unwrap_or(false)
        }));
        {
            let mut doc = ar_shadow.by_name("word/document.xml").unwrap();
            let mut text = String::new();
            doc.read_to_string(&mut text).unwrap();
            assert_eq!(text, "<w:document>VALID</w:document>");
        }
        let sub_dir = ar_shadow.by_name("sub/").unwrap();
        assert!(sub_dir.is_dir());
        assert_eq!(sub_dir.unix_mode(), Some(0o040_755));
    }

    #[test]
    fn issue_420_sfx_zip64_offset_and_unicode_path_0x7075() {
        // 1. SFX stub + duplicate ZIP32 entries must still detect duplicates.
        let mut raw_dup = build_sample_docx_bytes(&[
            ("word/media/dup.png", b"first", CompressionMethod::Stored),
            ("word/media/duq.png", b"second", CompressionMethod::Stored),
        ]);
        let needle = b"word/media/duq.png";
        let repl = b"word/media/dup.png";
        for i in 0..=raw_dup.len() - needle.len() {
            if &raw_dup[i..i + needle.len()] == needle {
                raw_dup[i..i + needle.len()].copy_from_slice(repl);
            }
        }
        let mut sfx_zip32 = vec![0x90u8; 256];
        sfx_zip32.extend_from_slice(&raw_dup);
        let pkg_sfx32 = DocxPackage::from_bytes(sfx_zip32).unwrap();
        assert_eq!(
            pkg_sfx32.duplicate_zip_entries(),
            vec![("word/media/dup.png".to_string(), 2)]
        );

        // 2. SFX stub + ZIP64 EOCD locator must NOT fail preflight with ZipBombLimitExceeded
        //    and must still detect duplicates in CD.
        let eocd_off = raw_dup.len() - 22;
        assert_eq!(&raw_dup[eocd_off..eocd_off + 4], &[0x50, 0x4b, 0x05, 0x06]);
        let cd_size =
            u32::from_le_bytes(raw_dup[eocd_off + 12..eocd_off + 16].try_into().unwrap()) as u64;
        let cd_offset =
            u32::from_le_bytes(raw_dup[eocd_off + 16..eocd_off + 20].try_into().unwrap()) as u64;
        let entry_count =
            u16::from_le_bytes(raw_dup[eocd_off + 10..eocd_off + 12].try_into().unwrap()) as u64;

        let mut zip64_body = raw_dup[..eocd_off].to_vec();
        let z64_rel_off = zip64_body.len() as u64;
        let mut z64 = [0u8; 56];
        z64[0..4].copy_from_slice(&[0x50, 0x4b, 0x06, 0x06]);
        z64[4..12].copy_from_slice(&44u64.to_le_bytes());
        z64[12..14].copy_from_slice(&45u16.to_le_bytes());
        z64[14..16].copy_from_slice(&45u16.to_le_bytes());
        z64[24..32].copy_from_slice(&entry_count.to_le_bytes());
        z64[32..40].copy_from_slice(&entry_count.to_le_bytes());
        z64[40..48].copy_from_slice(&cd_size.to_le_bytes());
        z64[48..56].copy_from_slice(&cd_offset.to_le_bytes());
        zip64_body.extend_from_slice(&z64);

        let mut loc = [0u8; 20];
        loc[0..4].copy_from_slice(&[0x50, 0x4b, 0x06, 0x07]);
        loc[8..16].copy_from_slice(&z64_rel_off.to_le_bytes());
        loc[16..20].copy_from_slice(&1u32.to_le_bytes());
        zip64_body.extend_from_slice(&loc);

        let mut eocd = raw_dup[eocd_off..].to_vec();
        eocd[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
        eocd[10..12].copy_from_slice(&u16::MAX.to_le_bytes());
        eocd[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        eocd[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        zip64_body.extend_from_slice(&eocd);

        let mut sfx_zip64 = vec![0x4Du8; 300];
        sfx_zip64.extend_from_slice(&zip64_body);
        let pkg_sfx64 = DocxPackage::from_bytes(sfx_zip64).unwrap();
        assert_eq!(
            pkg_sfx64.duplicate_zip_entries(),
            vec![("word/media/dup.png".to_string(), 2)]
        );

        // 3. Info-ZIP 0x7075 Unicode Path extra field: shared ASCII fallback names with
        //    distinct UTF-8 0x7075 paths must NOT be reported as duplicates.
        let ascii_fallback_a = b"word/media/f1.png";
        let ascii_fallback_b = b"word/media/f2.png";
        let shared_fallback = b"word/media/f_.png";
        let utf8_a = "word/media/图1.png";
        let utf8_b = "word/media/图2.png";
        let mut extra_a = vec![1u8];
        extra_a.extend_from_slice(&test_crc32(shared_fallback).to_le_bytes());
        extra_a.extend_from_slice(utf8_a.as_bytes());
        let mut extra_b = vec![1u8];
        extra_b.extend_from_slice(&test_crc32(shared_fallback).to_le_bytes());
        extra_b.extend_from_slice(utf8_b.as_bytes());

        let mut buf = Cursor::new(Vec::new());
        {
            #[allow(clippy::disallowed_methods)]
            let mut w = ZipWriter::new(&mut buf);
            let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            w.start_file("word/document.xml", stored).unwrap();
            w.write_all(b"<w:document><w:body/></w:document>").unwrap();
            w.start_file("word/dup.txt", stored).unwrap();
            w.write_all(b"d1").unwrap();
            w.start_file("word/duq.txt", stored).unwrap();
            w.write_all(b"d2").unwrap();
            let mut opts_a = zip::write::FullFileOptions::default()
                .compression_method(CompressionMethod::Stored);
            opts_a
                .add_extra_field(0x7075, extra_a.into_boxed_slice(), false)
                .unwrap();
            w.start_file("word/media/f1.png", opts_a).unwrap();
            w.write_all(b"img1").unwrap();
            let mut opts_b = zip::write::FullFileOptions::default()
                .compression_method(CompressionMethod::Stored);
            opts_b
                .add_extra_field(0x7075, extra_b.into_boxed_slice(), false)
                .unwrap();
            w.start_file("word/media/f2.png", opts_b).unwrap();
            w.write_all(b"img2").unwrap();
            w.finish().unwrap();
        }
        let mut raw_0x7075 = buf.into_inner();
        for (old, new) in [
            (b"word/duq.txt".as_slice(), b"word/dup.txt".as_slice()),
            (ascii_fallback_a.as_slice(), shared_fallback.as_slice()),
            (ascii_fallback_b.as_slice(), shared_fallback.as_slice()),
        ] {
            for i in 0..=raw_0x7075.len() - old.len() {
                if &raw_0x7075[i..i + old.len()] == old {
                    raw_0x7075[i..i + old.len()].copy_from_slice(new);
                }
            }
        }
        let pkg_upath = DocxPackage::from_bytes(raw_0x7075).unwrap();
        assert_eq!(
            pkg_upath.duplicate_zip_entries(),
            vec![("word/dup.txt".to_string(), 2)]
        );

        // 4. CP437 non-UTF-8 fallback in raw CD names must match ZipArchive's CP437 decode
        //    (e.g. 0x82 -> 'é'), not U+FFFD replacement.
        let mut cp437_buf = Cursor::new(Vec::new());
        {
            #[allow(clippy::disallowed_methods)]
            let mut w = ZipWriter::new(&mut cp437_buf);
            let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            w.start_file("word/document.xml", stored).unwrap();
            w.write_all(b"<w:document><w:body/></w:document>").unwrap();
            w.start_file("word/dup.txt", stored).unwrap();
            w.write_all(b"d1").unwrap();
            w.start_file("word/duq.txt", stored).unwrap();
            w.write_all(b"d2").unwrap();
            w.start_file("word/media/caf_.png", stored).unwrap();
            w.write_all(b"img").unwrap();
            w.start_file("word/media/cag_.png", stored).unwrap();
            w.write_all(b"img").unwrap();
            w.finish().unwrap();
        }
        let mut raw_cp437 = cp437_buf.into_inner();
        for (old, new) in [
            (b"word/duq.txt".as_slice(), b"word/dup.txt".as_slice()),
            (
                b"word/media/caf_.png".as_slice(),
                b"word/media/caf\x82.png".as_slice(),
            ),
            (
                b"word/media/cag_.png".as_slice(),
                b"word/media/caf\x82.png".as_slice(),
            ),
        ] {
            for i in 0..=raw_cp437.len() - old.len() {
                if &raw_cp437[i..i + old.len()] == old {
                    raw_cp437[i..i + old.len()].copy_from_slice(new);
                }
            }
        }
        let pkg_cp437 = DocxPackage::from_bytes(raw_cp437).unwrap();
        assert_eq!(
            pkg_cp437.duplicate_zip_entries(),
            vec![
                ("word/dup.txt".to_string(), 2),
                ("word/media/caf\u{00e9}.png".to_string(), 2),
            ]
        );
    }

    #[test]
    fn issue_420_encrypted_auxiliary_entry_allows_part_size_and_part_sizes() {
        let mut raw = build_sample_docx_bytes(&[
            (
                "word/media/img.png",
                b"\x89PNG\r\n\x1a\n1234",
                CompressionMethod::Stored,
            ),
            (
                "customData/secret.bin",
                b"encrypted-payload",
                CompressionMethod::Stored,
            ),
        ]);

        // Set GP bit 0 (0x0001 = encrypted) on customData/secret.bin in LFH and CD.
        let name = b"customData/secret.bin";
        let mut patched_lfh = false;
        let mut patched_cd = false;
        for i in 0..raw.len().saturating_sub(46 + name.len()) {
            if raw[i..i + 4] == [0x50, 0x4b, 0x03, 0x04]
                && raw.get(i + 30..i + 30 + name.len()) == Some(name.as_slice())
            {
                let flags = u16::from_le_bytes([raw[i + 6], raw[i + 7]]) | 0x0001;
                raw[i + 6..i + 8].copy_from_slice(&flags.to_le_bytes());
                patched_lfh = true;
            }
            if raw[i..i + 4] == [0x50, 0x4b, 0x01, 0x02]
                && raw.get(i + 46..i + 46 + name.len()) == Some(name.as_slice())
            {
                let flags = u16::from_le_bytes([raw[i + 8], raw[i + 9]]) | 0x0001;
                raw[i + 8..i + 10].copy_from_slice(&flags.to_le_bytes());
                patched_cd = true;
            }
        }
        assert!(patched_lfh && patched_cd);

        let pkg = DocxPackage::from_bytes(raw).unwrap();
        assert_eq!(pkg.part_size("customData/secret.bin").unwrap(), 17);
        let sizes = pkg.part_sizes().unwrap();
        assert_eq!(sizes.get("customData/secret.bin").copied(), Some(17));
        assert_eq!(sizes.get("word/media/img.png").copied(), Some(12));
    }

    #[test]
    fn issue_420_ole2_check_distinguishes_encrypted_package_from_legacy_doc() {
        let legacy_doc = build_minimal_cfb_v3(&["WordDocument", "1Table"]);
        assert!(
            !matches!(
                DocxPackage::from_bytes(legacy_doc.clone()),
                Err(PkgError::EncryptedPackage)
            ),
            "unencrypted legacy .doc CFB must not be flagged as EncryptedPackage"
        );
        assert!(matches!(
            DocxPackage::from_bytes(legacy_doc),
            Err(PkgError::Zip(_))
        ));

        let encrypted_docx = build_minimal_cfb_v3(&["EncryptionInfo", "EncryptedPackage"]);
        assert!(matches!(
            DocxPackage::from_bytes(encrypted_docx),
            Err(PkgError::EncryptedPackage)
        ));
    }

    #[test]
    fn issue_420_resolve_rel_target_checked_accepts_valid_dot_segments() {
        assert_eq!(
            resolve_rel_target_checked("word/_rels/document.xml.rels", "./media/image1.png")
                .unwrap(),
            "word/media/image1.png"
        );
        assert_eq!(
            resolve_rel_target_checked("word/_rels/document.xml.rels", "media/./image1.png")
                .unwrap(),
            "word/media/image1.png"
        );
        assert_eq!(
            resolve_rel_target_checked("word/_rels/document.xml.rels", "./../customXml/item1.xml")
                .unwrap(),
            "customXml/item1.xml"
        );
        assert_eq!(
            resolve_rel_target_checked("_rels/.rels", "./word/document.xml").unwrap(),
            "word/document.xml"
        );
        for bad in [
            ".",
            "./.",
            "media/.",
            "./",
            "./../../../secret.txt",
            "media//image1.png",
        ] {
            assert!(
                matches!(
                    resolve_rel_target_checked("word/_rels/document.xml.rels", bad),
                    Err(PkgError::InvalidPartName(_))
                ),
                "expected InvalidPartName for '{bad}'"
            );
        }
    }

    #[test]
    fn issue_420_remove_part_nonexistent_is_zero_touch_and_save_atomic_preserves_backup_on_failure()
    {
        let _dir_guard = crate::atomic::TempDirGuard::create_unique("wordx_pkg_420_atomic");
        let dir = _dir_guard.path().to_path_buf();

        // 1. remove_part on nonexistent part is a zero-touch no-op.
        let target = dir.join("paper.docx");
        let v1 = build_sample_docx_bytes(&[("word/tag.txt", b"v1", CompressionMethod::Stored)]);
        fs::write(&target, &v1).unwrap();
        let mut pkg = DocxPackage::open(&target).unwrap();
        pkg.remove_part("word/nonexistent.xml");
        assert!(!pkg.has_effective_changes().unwrap());
        let rep = pkg.save_atomic(&target, SaveOptions::default()).unwrap();
        assert_eq!(rep.bytes_written, 0);
        assert!(!session_backup_path(&target).exists());

        // Adding then removing an in-memory part is also zero-touch.
        pkg.set_part_bytes("word/temp.xml", b"<x/>".to_vec());
        pkg.remove_part("word/temp.xml");
        assert!(!pkg.has_effective_changes().unwrap());

        // 2. save_atomic must NOT clobber existing backup when write_to_zip fails.
        let src = dir.join("source.docx");
        let dest = dir.join("dest.docx");
        let v_dest =
            build_sample_docx_bytes(&[("word/tag.txt", b"dest", CompressionMethod::Stored)]);
        let v_backup = build_sample_docx_bytes(&[(
            "word/tag.txt",
            b"sentinel-backup",
            CompressionMethod::Stored,
        )]);
        fs::write(&src, &v1).unwrap();
        fs::write(&dest, &v_dest).unwrap();
        let backup = session_backup_path(&dest);
        fs::write(&backup, &v_backup).unwrap();

        let mut broken_pkg = DocxPackage::open(&src).unwrap();
        broken_pkg.set_part_bytes("word/tag.txt", b"new-content".to_vec());
        fs::remove_file(&src).unwrap();

        let err = broken_pkg
            .save_atomic(&dest, SaveOptions::default())
            .unwrap_err();
        assert!(matches!(err, PkgError::Io(_)));
        assert_eq!(fs::read(&dest).unwrap(), v_dest);
        assert_eq!(fs::read(&backup).unwrap(), v_backup);
    }

    #[test]
    fn issue_420_large_sfx_zip64_without_sentinels_and_embedded_cdfh_decoy() {
        let mut decoy_payload = vec![b'A'; 64];
        decoy_payload.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
        decoy_payload.extend_from_slice(&[0xBB; 64]);

        let mut raw_dup = build_sample_docx_bytes(&[
            (
                "word/embeddings/decoy.bin",
                &decoy_payload,
                CompressionMethod::Stored,
            ),
            ("word/media/dup.png", b"first", CompressionMethod::Stored),
            ("word/media/duq.png", b"second", CompressionMethod::Stored),
        ]);
        let needle = b"word/media/duq.png";
        let repl = b"word/media/dup.png";
        for i in 0..=raw_dup.len() - needle.len() {
            if &raw_dup[i..i + needle.len()] == needle {
                raw_dup[i..i + needle.len()].copy_from_slice(repl);
            }
        }

        let mut large_sfx_zip32 = vec![0x90u8; 1_200_000];
        large_sfx_zip32.extend_from_slice(&raw_dup);
        let pkg32 = DocxPackage::from_bytes(large_sfx_zip32).unwrap();
        assert_eq!(
            pkg32.duplicate_zip_entries(),
            vec![("word/media/dup.png".to_string(), 2)]
        );

        // Build ZIP64 EOCD + Locator prepended by a >1 MiB SFX stub with decoy PK\x01\x02 in payload.
        let eocd_off = raw_dup.len() - 22;
        let cd_size =
            u32::from_le_bytes(raw_dup[eocd_off + 12..eocd_off + 16].try_into().unwrap()) as u64;
        let cd_offset =
            u32::from_le_bytes(raw_dup[eocd_off + 16..eocd_off + 20].try_into().unwrap()) as u64;
        let entry_count =
            u16::from_le_bytes(raw_dup[eocd_off + 10..eocd_off + 12].try_into().unwrap()) as u64;

        let mut zip64_body = raw_dup[..eocd_off].to_vec();
        let z64_rel_off = zip64_body.len() as u64;
        let mut z64 = [0u8; 56];
        z64[0..4].copy_from_slice(&[0x50, 0x4b, 0x06, 0x06]);
        z64[4..12].copy_from_slice(&44u64.to_le_bytes());
        z64[12..14].copy_from_slice(&45u16.to_le_bytes());
        z64[14..16].copy_from_slice(&45u16.to_le_bytes());
        z64[24..32].copy_from_slice(&entry_count.to_le_bytes());
        z64[32..40].copy_from_slice(&entry_count.to_le_bytes());
        z64[40..48].copy_from_slice(&cd_size.to_le_bytes());
        z64[48..56].copy_from_slice(&cd_offset.to_le_bytes());
        zip64_body.extend_from_slice(&z64);

        let mut loc = [0u8; 20];
        loc[0..4].copy_from_slice(&[0x50, 0x4b, 0x06, 0x07]);
        loc[8..16].copy_from_slice(&z64_rel_off.to_le_bytes());
        loc[16..20].copy_from_slice(&1u32.to_le_bytes());
        zip64_body.extend_from_slice(&loc);

        // Variant A: EOCD32 has non-sentinel entry_count/cd_size and cd_offset = u32::MAX.
        let mut zip64_sentinel_off = zip64_body.clone();
        let mut eocd_sentinel = raw_dup[eocd_off..].to_vec();
        eocd_sentinel[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        zip64_sentinel_off.extend_from_slice(&eocd_sentinel);

        let sfx_len = 1_200_000usize;
        let mut large_sfx_zip64 = vec![0x90u8; sfx_len];
        large_sfx_zip64.extend_from_slice(&zip64_sentinel_off);
        let pkg64 = DocxPackage::from_bytes(large_sfx_zip64).unwrap();
        assert_eq!(
            pkg64.duplicate_zip_entries(),
            vec![("word/media/dup.png".to_string(), 2)]
        );

        // Variant B: read_eocd_summary with non-sentinel EOCD32 fields + unadjusted ZIP64+SFX.
        let mut zip64_no_sentinel = zip64_body;
        zip64_no_sentinel.extend_from_slice(&raw_dup[eocd_off..]);
        let mut large_sfx_nosent = vec![0x90u8; sfx_len];
        large_sfx_nosent.extend_from_slice(&zip64_no_sentinel);
        let summary = read_eocd_summary(&mut Cursor::new(&large_sfx_nosent))
            .unwrap()
            .unwrap();
        assert_eq!(summary.cd_abs_offset, (sfx_len as u64) + cd_offset);
        assert_eq!(summary.cd_size, cd_size);
        assert_eq!(summary.entry_count, entry_count);
    }

    #[test]
    fn issue_420_cfb_external_difat_chain_detects_encrypted_vs_legacy_doc() {
        struct SparseSectorReader {
            sectors: BTreeMap<u64, [u8; 512]>,
            len: u64,
            pos: u64,
        }

        impl Read for SparseSectorReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.pos >= self.len || buf.is_empty() {
                    return Ok(0);
                }
                let sec_idx = self.pos / 512;
                let off = (self.pos % 512) as usize;
                let avail = (512 - off)
                    .min(buf.len())
                    .min((self.len - self.pos) as usize);
                if let Some(sec) = self.sectors.get(&sec_idx) {
                    buf[..avail].copy_from_slice(&sec[off..off + avail]);
                } else {
                    buf[..avail].fill(0xFF);
                }
                self.pos += avail as u64;
                Ok(avail)
            }
        }

        impl Seek for SparseSectorReader {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                let next = match pos {
                    SeekFrom::Start(p) => i128::from(p),
                    SeekFrom::End(d) => i128::from(self.len) + i128::from(d),
                    SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
                };
                if next < 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "negative seek",
                    ));
                }
                self.pos = next as u64;
                Ok(self.pos)
            }
        }

        let make_sparse_cfb = |second_dir_stream_name: &str| -> SparseSectorReader {
            let mut sectors: BTreeMap<u64, [u8; 512]> = BTreeMap::new();
            // Header at sector index 0 (file offset 0)
            let mut hdr = [0u8; 512];
            hdr[0..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
            hdr[26..28].copy_from_slice(&0x0003u16.to_le_bytes());
            hdr[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes());
            hdr[30..32].copy_from_slice(&9u16.to_le_bytes());
            // Put first directory sector at sector 31_000 (requires external DIFAT: fat_idx = 242,
            // hop 1 in 2nd external DIFAT sector when entries_per_difat = 127).
            let dir1_hi: u32 = 31_000;
            let dir2_hi: u32 = 31_001;
            hdr[48..52].copy_from_slice(&dir1_hi.to_le_bytes());
            hdr[68..72].copy_from_slice(&1u32.to_le_bytes()); // first_difat_sector = 1
            hdr[72..76].copy_from_slice(&2u32.to_le_bytes()); // num_difat_sectors = 2
            for slot in (76..512).step_by(4) {
                hdr[slot..slot + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            }
            sectors.insert(0, hdr);

            // External DIFAT sector 1 (file sector 2): next = sector 2
            let mut difat1 = [0xFFu8; 512];
            difat1[127 * 4..128 * 4].copy_from_slice(&2u32.to_le_bytes());
            sectors.insert(2, difat1);

            let mut difat2 = [0xFFu8; 512];
            // FAT sector for fat_idx=242 sits at sector 5
            difat2[6 * 4..7 * 4].copy_from_slice(&5u32.to_le_bytes());
            difat2[127 * 4..128 * 4].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
            sectors.insert(3, difat2);

            // FAT sector 5 (file sector 6): entry (31_000 % 128 = 24) -> dir2_hi; entry 25 -> ENDOFCHAIN
            let mut fat = [0xFFu8; 512];
            fat[24 * 4..25 * 4].copy_from_slice(&dir2_hi.to_le_bytes());
            fat[25 * 4..26 * 4].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
            sectors.insert(6, fat);

            let write_dir_entry = |slot: &mut [u8], name: &str, obj_type: u8| {
                let utf16: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                for (idx, unit) in utf16.iter().enumerate() {
                    slot[idx * 2..idx * 2 + 2].copy_from_slice(&unit.to_le_bytes());
                }
                slot[64..66].copy_from_slice(&((utf16.len() * 2) as u16).to_le_bytes());
                slot[66] = obj_type;
            };

            let mut d1 = [0u8; 512];
            write_dir_entry(&mut d1[0..128], "Root Entry", 5);
            write_dir_entry(&mut d1[128..256], "\x06DataSpaces", 1);
            sectors.insert(u64::from(dir1_hi) + 1, d1);

            let mut d2 = [0u8; 512];
            write_dir_entry(&mut d2[0..128], second_dir_stream_name, 2);
            sectors.insert(u64::from(dir2_hi) + 1, d2);

            SparseSectorReader {
                sectors,
                len: (u64::from(dir2_hi) + 2) * 512,
                pos: 0,
            }
        };

        let mut enc_reader = make_sparse_cfb("EncryptedPackage");
        assert!(matches!(
            check_ole2_encrypted_header(&mut enc_reader),
            Err(PkgError::EncryptedPackage)
        ));

        let mut doc_reader = make_sparse_cfb("WordDocument");
        assert!(check_ole2_encrypted_header(&mut doc_reader).is_ok());
    }

    #[test]
    fn issue_420_slashless_dir_entry_does_not_shadow_modified_part() {
        let mut buf = Cursor::new(Vec::new());
        {
            #[allow(clippy::disallowed_methods)]
            let mut w = ZipWriter::new(&mut buf);
            let deflated =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            w.start_file("word/document.xml", deflated).unwrap();
            w.write_all(b"<w:document><w:body/></w:document>").unwrap();
            // Create a directory entry without trailing slash using Unix directory mode 0o040755.
            let dir_opts = SimpleFileOptions::default().unix_permissions(0o040_755);
            w.start_file("sub", dir_opts).unwrap();
            w.finish().unwrap();
        }
        let mut pkg = DocxPackage::from_bytes(buf.into_inner()).unwrap();
        pkg.set_part_bytes("sub", b"file-payload".to_vec());
        assert!(pkg.has_part("sub"));
        let (saved, _, _) = pkg.save_to_bytes().unwrap();
        let reopened = DocxPackage::from_bytes(saved).unwrap();
        assert_eq!(reopened.read_part_bytes("sub").unwrap(), b"file-payload");
    }
}
