mod atomic;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub use atomic::{
    refresh_session_backup, session_backup_path, sha256_file_hex, sha256_hex, strip_quarantine,
    write_bytes_atomic,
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
    raw_entry_names: Vec<String>,
    original_order: Vec<String>,
    entry_index: HashMap<String, usize>,
    modified_parts: BTreeMap<String, Vec<u8>>,
    removed_parts: BTreeSet<String>,
}

/// Normalizes ZIP entry paths to forward slashes (`/`), preventing Windows backslash corruption.
pub fn normalize_part_name(name: &str) -> String {
    name.replace('\\', "/").trim_start_matches('/').to_string()
}

fn read_raw_cd_entry_names<R: Read + Seek>(reader: &mut R) -> Result<Vec<String>, PkgError> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    if file_len < 22 {
        return Ok(Vec::new());
    }

    let tail_len = file_len.min(22 + 65_535) as usize;
    let tail_start = file_len - tail_len as u64;
    reader.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; tail_len];
    reader.read_exact(&mut tail)?;

    let mut eocd_pos = None;
    for pos in (0..=tail_len - 22).rev() {
        if tail[pos..pos + 4] == [0x50, 0x4b, 0x05, 0x06] {
            let comment_len = u16::from_le_bytes([tail[pos + 20], tail[pos + 21]]) as usize;
            if pos + 22 + comment_len == tail_len {
                eocd_pos = Some(pos);
                break;
            }
        }
    }

    let Some(pos) = eocd_pos else {
        return Ok(Vec::new());
    };

    let mut cd_size = u32::from_le_bytes([
        tail[pos + 12],
        tail[pos + 13],
        tail[pos + 14],
        tail[pos + 15],
    ]) as u64;
    let mut cd_offset = u32::from_le_bytes([
        tail[pos + 16],
        tail[pos + 17],
        tail[pos + 18],
        tail[pos + 19],
    ]) as u64;

    if cd_size == u32::MAX as u64 || cd_offset == u32::MAX as u64 {
        let eocd_abs = tail_start + pos as u64;
        if eocd_abs >= 20 {
            reader.seek(SeekFrom::Start(eocd_abs - 20))?;
            let mut loc = [0u8; 20];
            reader.read_exact(&mut loc)?;
            if loc[0..4] == [0x50, 0x4b, 0x06, 0x07] {
                let z64_off = u64::from_le_bytes(loc[8..16].try_into().unwrap_or([0; 8]));
                if z64_off + 56 <= file_len {
                    reader.seek(SeekFrom::Start(z64_off))?;
                    let mut z64 = [0u8; 56];
                    reader.read_exact(&mut z64)?;
                    if z64[0..4] == [0x50, 0x4b, 0x06, 0x06] {
                        cd_size = u64::from_le_bytes(z64[40..48].try_into().unwrap_or([0; 8]));
                        cd_offset = u64::from_le_bytes(z64[48..56].try_into().unwrap_or([0; 8]));
                    }
                }
            }
        }
    }

    if cd_size == 0
        || cd_offset.saturating_add(cd_size) > file_len
        || cd_size > 256 * 1024 * 1024
    {
        return Ok(Vec::new());
    }

    reader.seek(SeekFrom::Start(cd_offset))?;
    let mut cd_buf = vec![0u8; cd_size as usize];
    reader.read_exact(&mut cd_buf)?;

    let mut names = Vec::new();
    let mut cursor = 0usize;
    while cursor + 46 <= cd_buf.len() {
        if cd_buf[cursor..cursor + 4] != [0x50, 0x4b, 0x01, 0x02] {
            break;
        }
        let fname_len = u16::from_le_bytes([cd_buf[cursor + 28], cd_buf[cursor + 29]]) as usize;
        let extra_len = u16::from_le_bytes([cd_buf[cursor + 30], cd_buf[cursor + 31]]) as usize;
        let comment_len = u16::from_le_bytes([cd_buf[cursor + 32], cd_buf[cursor + 33]]) as usize;
        let name_start = cursor + 46;
        let name_end = name_start + fname_len;
        if name_end > cd_buf.len() {
            break;
        }
        let raw_name = String::from_utf8_lossy(&cd_buf[name_start..name_end]);
        names.push(normalize_part_name(&raw_name));
        cursor = name_end + extra_len + comment_len;
    }
    Ok(names)
}

fn build_entry_index<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
) -> Result<(Vec<String>, HashMap<String, usize>), PkgError> {
    let len = archive.len();
    let mut original_order = Vec::with_capacity(len);
    let mut entry_index = HashMap::with_capacity(len);
    for i in 0..len {
        let raw_file = archive.by_index_raw(i)?;
        let norm = normalize_part_name(raw_file.name());
        entry_index.entry(norm.clone()).or_insert(i);
        original_order.push(norm);
    }
    Ok((original_order, entry_index))
}

impl DocxPackage {
    /// Opens a `.docx` file from disk, indexing its Central Directory without
    /// loading the archive or decompressing media entries into memory.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, PkgError> {
        let path = path.as_ref().to_path_buf();
        let mut file = BufReader::new(fs::File::open(&path)?);
        let raw_entry_names = read_raw_cd_entry_names(&mut file)?;
        file.seek(SeekFrom::Start(0))?;
        let mut archive = ZipArchive::new(file)?;
        let (original_order, entry_index) = build_entry_index(&mut archive)?;
        drop(archive);
        Ok(Self {
            source: PackageSource::File(path),
            raw_entry_names,
            original_order,
            entry_index,
            modified_parts: BTreeMap::new(),
            removed_parts: BTreeSet::new(),
        })
    }

    /// Loads a `.docx` container from raw ZIP bytes.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, PkgError> {
        let mut cursor = Cursor::new(&bytes);
        let raw_entry_names = read_raw_cd_entry_names(&mut cursor)?;
        cursor.set_position(0);
        let mut archive = ZipArchive::new(cursor)?;
        let (original_order, entry_index) = build_entry_index(&mut archive)?;
        drop(archive);
        Ok(Self {
            source: PackageSource::Bytes(bytes),
            raw_entry_names,
            original_order,
            entry_index,
            modified_parts: BTreeMap::new(),
            removed_parts: BTreeSet::new(),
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
        let norm = normalize_part_name(name);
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
                let mut buf = Vec::with_capacity(file.size() as usize);
                file.read_to_end(&mut buf)?;
                Ok(buf)
            }
            PackageSource::Bytes(bytes) => {
                let mut archive = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
                let mut file = archive.by_index(idx)?;
                let mut buf = Vec::with_capacity(file.size() as usize);
                file.read_to_end(&mut buf)?;
                Ok(buf)
            }
        }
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

    /// Returns normalized ZIP entry names that appear more than once in the raw Central Directory
    /// (excluding entries marked for removal), paired with their occurrence counts.
    pub fn duplicate_zip_entries(&self) -> Vec<(String, usize)> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for name in &self.raw_entry_names {
            if !self.removed_parts.contains(name) {
                *counts.entry(name.as_str()).or_insert(0) += 1;
            }
        }
        counts
            .into_iter()
            .filter_map(|(name, count)| (count > 1).then(|| (name.to_string(), count)))
            .collect()
    }

    /// Returns the uncompressed byte size of `name` without decompressing its payload.
    pub fn part_size(&self, name: &str) -> Result<u64, PkgError> {
        let norm = normalize_part_name(name);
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
                let file = archive.by_index(idx)?;
                Ok(file.size())
            }
            PackageSource::Bytes(bytes) => {
                let mut archive = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
                let file = archive.by_index(idx)?;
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
                    for (name, &idx) in &self.entry_index {
                        if !self.removed_parts.contains(name)
                            && !self.modified_parts.contains_key(name)
                        {
                            let file = archive.by_index(idx)?;
                            sizes.insert(name.clone(), file.size());
                        }
                    }
                }
                PackageSource::Bytes(bytes) => {
                    let mut archive = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
                    for (name, &idx) in &self.entry_index {
                        if !self.removed_parts.contains(name)
                            && !self.modified_parts.contains_key(name)
                        {
                            let file = archive.by_index(idx)?;
                            sizes.insert(name.clone(), file.size());
                        }
                    }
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
        let mut written_names = HashSet::with_capacity(archive.len());

        for i in 0..archive.len() {
            let raw_file = archive.by_index_raw(i)?;
            let norm = normalize_part_name(raw_file.name());
            if self.removed_parts.contains(&norm) {
                continue;
            }
            written_names.insert(norm.clone());

            if let Some(new_bytes) = self.modified_parts.get(&norm) {
                drop(raw_file);
                let opts =
                    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
                writer.start_file(&norm, opts)?;
                writer.write_all(new_bytes)?;
                rewritten += 1;
            } else if raw_file.name().contains('\\') {
                // Normalize backslash entry names into valid forward-slash ZIP paths.
                drop(raw_file);
                let mut entry = archive.by_index(i)?;
                let mut buf = Vec::with_capacity(entry.size() as usize);
                entry.read_to_end(&mut buf)?;
                let opts = SimpleFileOptions::default().compression_method(entry.compression());
                writer.start_file(&norm, opts)?;
                writer.write_all(&buf)?;
                rewritten += 1;
            } else {
                writer.raw_copy_file(raw_file)?;
                raw_copied += 1;
            }
        }

        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, data) in &self.modified_parts {
            if !written_names.contains(name.as_str()) && !self.removed_parts.contains(name) {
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

    /// Saves the package atomically by streaming directly to a same-directory temp file
    /// via `ZipWriter::new(BufWriter::new(tmp_file))` (`raw_copy_file` for untouched parts),
    /// refreshing the single rolling `*.backup_session.docx` when enabled, and clearing
    /// macOS quarantine.
    pub fn save_atomic(
        &self,
        dest: impl AsRef<Path>,
        opts: SaveOptions,
    ) -> Result<SaveReport, PkgError> {
        let dest = dest.as_ref();
        if let Some(ref expected) = opts.expected_sha256 {
            let expected_norm = expected.trim().to_ascii_lowercase();
            let actual = if dest.exists() {
                sha256_file_hex(dest)?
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

        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }

        let tmp_path = atomic::temp_path_for(dest);
        let write_res = (|| -> Result<(usize, usize, usize), PkgError> {
            let tmp_file = fs::File::create(&tmp_path)?;
            let buf_writer = BufWriter::with_capacity(64 * 1024, tmp_file);
            let mut zip_writer = ZipWriter::new(buf_writer);
            let (raw_copied_entries, rewritten_entries) = self.write_to_zip(&mut zip_writer)?;
            let mut buf_writer = zip_writer.finish()?;
            buf_writer.flush()?;
            let tmp_file = buf_writer.into_inner().map_err(|e| e.into_error())?;
            let bytes_written = tmp_file.metadata()?.len() as usize;
            tmp_file.sync_all()?;
            drop(tmp_file);
            // Any read File handle inside `write_to_zip` is already dropped before replacing `dest`.
            atomic::replace_file_cross_platform(&tmp_path, dest)?;
            Ok((bytes_written, raw_copied_entries, rewritten_entries))
        })();

        if write_res.is_err() && tmp_path.exists() {
            let _ = fs::remove_file(&tmp_path);
        }
        let (bytes_written, raw_copied_entries, rewritten_entries) = write_res?;

        if opts.strip_quarantine {
            strip_quarantine(dest);
        }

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

    #[test]
    fn streams_large_binary_media_preserving_crc_with_o1_lookup_and_cross_path_save() {
        let base_dir =
            std::env::temp_dir().join(format!("wordx_pkg_stream_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base_dir);
        fs::create_dir_all(&base_dir).unwrap();

        let src_path = base_dir.join("src.docx");
        let out_path = base_dir.join("out.docx");
        let large_bin: Vec<u8> = (0..(512 * 1024))
            .map(|i| ((i * 31 + 7) % 251) as u8)
            .collect();
        let src_bytes = build_sample_docx_bytes(&[
            ("word/media/large.bin", &large_bin, CompressionMethod::Stored),
            ("word/styles.xml", b"<w:styles/>", CompressionMethod::Deflated),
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
        assert_eq!(pkg.read_part_bytes("word/media/large.bin").unwrap(), large_bin);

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

        let _ = fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn detects_duplicate_zip_entries_and_reports_part_sizes() {
        let mut raw_bytes = build_sample_docx_bytes(&[
            ("word/media/unique.png", b"1234567", CompressionMethod::Stored),
            ("word/media/dup.png", b"abc", CompressionMethod::Stored),
            ("word/media/duq.png", b"defg", CompressionMethod::Stored),
            ("word/media/slash.png", b"12345", CompressionMethod::Deflated),
            ("word\\media\\slash.png", b"67890", CompressionMethod::Deflated),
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
}
