mod atomic;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub use atomic::{
    refresh_session_backup, session_backup_path, sha256_hex, strip_quarantine, write_bytes_atomic,
};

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
    #[error("missing required OOXML part: {0}")]
    MissingPart(String),
    #[error("target file is locked by another process (close it in Word first): {0}")]
    FileLocked(String),
    #[error("concurrent modification detected (expected sha256 '{expected}', actual '{actual}')")]
    ConcurrentModification { expected: String, actual: String },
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
}

/// In-memory OOXML `.docx` container backed by the original ZIP bytes so
/// untouched entries (such as 600 DPI media) are streamed with zero recompression.
#[derive(Debug, Clone)]
pub struct DocxPackage {
    original_bytes: Vec<u8>,
    original_order: Vec<String>,
    modified_parts: BTreeMap<String, Vec<u8>>,
    removed_parts: BTreeSet<String>,
}

/// Normalizes ZIP entry paths to forward slashes (`/`), preventing Windows backslash corruption.
pub fn normalize_part_name(name: &str) -> String {
    name.replace('\\', "/").trim_start_matches('/').to_string()
}

impl DocxPackage {
    /// Opens a `.docx` file from disk into memory without modifying the source file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, PkgError> {
        let bytes = fs::read(path.as_ref())?;
        Self::from_bytes(bytes)
    }

    /// Loads a `.docx` container from raw ZIP bytes.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, PkgError> {
        let mut archive = ZipArchive::new(Cursor::new(&bytes))?;
        let mut original_order = Vec::with_capacity(archive.len());
        for i in 0..archive.len() {
            let file = archive.by_index(i)?;
            original_order.push(normalize_part_name(file.name()));
        }
        Ok(Self {
            original_bytes: bytes,
            original_order,
            modified_parts: BTreeMap::new(),
            removed_parts: BTreeSet::new(),
        })
    }

    /// Returns all active ZIP entry names in archive order (plus newly added parts).
    pub fn part_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut seen = BTreeSet::new();
        for name in &self.original_order {
            if !self.removed_parts.contains(name) {
                seen.insert(name.clone());
                names.push(name.clone());
            }
        }
        for name in self.modified_parts.keys() {
            if !self.removed_parts.contains(name) && !seen.contains(name) {
                names.push(name.clone());
            }
        }
        names
    }

    /// Returns `true` if `name` exists in the active package.
    pub fn has_part(&self, name: &str) -> bool {
        let norm = normalize_part_name(name);
        if self.removed_parts.contains(&norm) {
            return false;
        }
        self.modified_parts.contains_key(&norm)
            || self.original_order.iter().any(|entry| entry == &norm)
    }

    /// Reads raw bytes for `name` (reflecting any in-memory edits).
    pub fn read_part_bytes(&self, name: &str) -> Result<Vec<u8>, PkgError> {
        let norm = normalize_part_name(name);
        if self.removed_parts.contains(&norm) {
            return Err(PkgError::MissingPart(norm));
        }
        if let Some(bytes) = self.modified_parts.get(&norm) {
            return Ok(bytes.clone());
        }
        let mut archive = ZipArchive::new(Cursor::new(&self.original_bytes))?;
        for i in 0..archive.len() {
            let mut file = archive.by_index(i)?;
            if normalize_part_name(file.name()) == norm {
                let mut buf = Vec::with_capacity(file.size() as usize);
                file.read_to_end(&mut buf)?;
                return Ok(buf);
            }
        }
        Err(PkgError::MissingPart(norm))
    }

    /// Reads UTF-8 XML/text content for `name`.
    pub fn read_part_string(&self, name: &str) -> Result<String, PkgError> {
        let norm = normalize_part_name(name);
        let bytes = self.read_part_bytes(&norm)?;
        String::from_utf8(bytes).map_err(|source| PkgError::Utf8 { part: norm, source })
    }

    /// Inserts or replaces a part in memory without mutating untouched entries.
    pub fn set_part_bytes(&mut self, name: impl AsRef<str>, data: Vec<u8>) {
        let norm = normalize_part_name(name.as_ref());
        self.removed_parts.remove(&norm);
        self.modified_parts.insert(norm, data);
    }

    /// Convenience helper for setting a UTF-8 part in memory.
    pub fn set_part_string(&mut self, name: impl AsRef<str>, content: &str) {
        self.set_part_bytes(name, content.as_bytes().to_vec());
    }

    /// Marks an entry for removal upon serialization.
    pub fn remove_part(&mut self, name: &str) {
        let norm = normalize_part_name(name);
        self.modified_parts.remove(&norm);
        self.removed_parts.insert(norm);
    }

    /// Serializes the package into ZIP bytes, using `raw_copy_file` for all
    /// untouched entries so media compression and CRCs stay byte-identical.
    pub fn save_to_bytes(&self) -> Result<(Vec<u8>, usize, usize), PkgError> {
        let mut out = Cursor::new(Vec::with_capacity(self.original_bytes.len() + 4096));
        let mut raw_copied = 0usize;
        let mut rewritten = 0usize;

        {
            let mut writer = ZipWriter::new(&mut out);
            let mut archive = ZipArchive::new(Cursor::new(&self.original_bytes))?;
            let mut written_names = BTreeSet::new();

            for i in 0..archive.len() {
                let raw_file = archive.by_index_raw(i)?;
                let norm = normalize_part_name(raw_file.name());
                if self.removed_parts.contains(&norm) {
                    continue;
                }
                written_names.insert(norm.clone());

                if let Some(new_bytes) = self.modified_parts.get(&norm) {
                    drop(raw_file);
                    let opts = SimpleFileOptions::default()
                        .compression_method(CompressionMethod::Deflated);
                    writer.start_file(&norm, opts)?;
                    writer.write_all(new_bytes)?;
                    rewritten += 1;
                } else if raw_file.name().contains('\\') {
                    // Normalize backslash entry names into valid forward-slash ZIP paths.
                    drop(raw_file);
                    let mut entry = archive.by_index(i)?;
                    let mut buf = Vec::with_capacity(entry.size() as usize);
                    entry.read_to_end(&mut buf)?;
                    let opts = SimpleFileOptions::default()
                        .compression_method(entry.compression());
                    writer.start_file(&norm, opts)?;
                    writer.write_all(&buf)?;
                    rewritten += 1;
                } else {
                    writer.raw_copy_file(raw_file)?;
                    raw_copied += 1;
                }
            }

            let opts =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (name, data) in &self.modified_parts {
                if !written_names.contains(name) && !self.removed_parts.contains(name) {
                    writer.start_file(name, opts)?;
                    writer.write_all(data)?;
                    rewritten += 1;
                }
            }

            writer.finish()?;
        }

        Ok((out.into_inner(), raw_copied, rewritten))
    }

    /// Returns the lowercase SHA-256 hex digest of the opened `.docx` container bytes.
    pub fn sha256_hex(&self) -> String {
        sha256_hex(&self.original_bytes)
    }

    /// Saves the package atomically to `dest`, refreshing the single rolling
    /// `*.backup_session.docx` when enabled and clearing macOS quarantine.
    pub fn save_atomic(
        &self,
        dest: impl AsRef<Path>,
        opts: SaveOptions,
    ) -> Result<SaveReport, PkgError> {
        let dest = dest.as_ref();
        if let Some(ref expected) = opts.expected_sha256 {
            let expected_norm = expected.trim().to_ascii_lowercase();
            let actual = if dest.exists() {
                sha256_hex(&fs::read(dest)?)
            } else {
                "<missing>".to_string()
            };
            if actual != expected_norm {
                return Err(PkgError::ConcurrentModification {
                    expected: expected_norm,
                    actual,
                });
            }
        }

        let backup_path = if opts.session_backup && dest.exists() {
            Some(refresh_session_backup(dest)?)
        } else {
            None
        };

        let (bytes, raw_copied_entries, rewritten_entries) = self.save_to_bytes()?;
        let bytes_written = bytes.len();
        write_bytes_atomic(dest, &bytes, opts.strip_quarantine)?;

        Ok(SaveReport {
            destination: dest.to_path_buf(),
            backup_path,
            bytes_written,
            raw_copied_entries,
            rewritten_entries,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_sample_docx_bytes(extra_entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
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
        assert!(ar.file_names().any(|n| n == "word/media/image1.png"));
        assert!(!ar.file_names().any(|n| n.contains('\\')));
    }

    #[test]
    fn single_rolling_session_backup_leaves_no_clutter() {
        let base_dir = std::env::temp_dir().join(format!("wordx_pkg_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base_dir);
        fs::create_dir_all(&base_dir).unwrap();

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

        let _ = fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn enforces_expected_sha256_before_modifying_target() {
        let base_dir =
            std::env::temp_dir().join(format!("wordx_pkg_sha_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base_dir);
        fs::create_dir_all(&base_dir).unwrap();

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

        let _ = fs::remove_dir_all(&base_dir);
    }
}
