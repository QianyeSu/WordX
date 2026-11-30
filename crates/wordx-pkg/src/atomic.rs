use std::fs;
use std::io::{BufRead, BufReader, Write};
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
    parent.join(format!(".{file_name}.{pid}.wordx.tmp"))
}

/// Refreshes the single rolling session backup from `src` by streaming through a
/// same-directory temp file (`fs::copy` + `sync_all` + atomic replace) with zero
/// full-file RAM buffering.
pub fn refresh_session_backup(src: &Path) -> Result<PathBuf, PkgError> {
    let backup = session_backup_path(src);
    let parent = backup
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = temp_path_for(&backup);
    let res = (|| -> Result<(), PkgError> {
        fs::copy(src, &tmp_path)?;
        #[cfg(windows)]
        let f = fs::OpenOptions::new().write(true).open(&tmp_path)?;
        #[cfg(not(windows))]
        let f = fs::File::open(&tmp_path)?;
        f.sync_all()?;
        drop(f);
        replace_file_cross_platform(&tmp_path, &backup)?;
        Ok(())
    })();

    if res.is_err() && tmp_path.exists() {
        let _ = fs::remove_file(&tmp_path);
    }
    res?;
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

    let tmp_path = temp_path_for(dest);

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
pub(crate) fn replace_file_cross_platform(tmp: &Path, dest: &Path) -> Result<(), PkgError> {
    fs::rename(tmp, dest)?;
    Ok(())
}

#[cfg(windows)]
pub(crate) fn replace_file_cross_platform(tmp: &Path, dest: &Path) -> Result<(), PkgError> {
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

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
    0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
    0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
    0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
    0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
    0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
    0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
    0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8]) {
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

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);

        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                Self::compress(&mut self.state, &self.buf);
                self.buf_len = 0;
            }
        }

        let mut chunks = data.chunks_exact(64);
        for block in &mut chunks {
            Self::compress(&mut self.state, block);
        }

        let rem = chunks.remainder();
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

        for block in tail[..pad_len].chunks_exact(64) {
            Self::compress(&mut self.state, block);
        }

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

/// Streams a file through a 64 KiB `BufReader` loop to compute its lowercase
/// hexadecimal SHA-256 digest without loading the file into memory.
pub fn sha256_file_hex(path: &Path) -> Result<String, PkgError> {
    let file = fs::File::open(path)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha256::new();
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let len = chunk.len();
        hasher.update(chunk);
        reader.consume(len);
    }
    Ok(hasher.finalize_hex())
}

#[cfg(test)]
mod tests {
    use super::{sha256_file_hex, sha256_hex};
    use std::fs;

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

        let tmp = std::env::temp_dir().join(format!("wordx_sha_stream_{}.bin", std::process::id()));
        fs::write(&tmp, &p130k).unwrap();
        assert_eq!(sha256_file_hex(&tmp).unwrap(), sha256_hex(&p130k));
        let _ = fs::remove_file(&tmp);
    }
}
