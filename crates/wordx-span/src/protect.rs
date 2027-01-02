//! Pure-Rust OOXML `<w:documentProtection>` Agile password hashing (ECMA-376 Part 1 §17.15.1.29).
//!
//! Implements FIPS 180-4 SHA-512 / SHA-384, RFC 4648 Base64 encoding/decoding, and OS-provided
//! cryptographically secure random salt generation without external or native C crypto dependencies.

/// Default OOXML Agile hash algorithm SID (`14` = SHA-512).
pub const CRYPT_ALG_SID_SHA512: u32 = 14;
/// OOXML Agile hash algorithm SID (`13` = SHA-384).
pub const CRYPT_ALG_SID_SHA384: u32 = 13;
/// Default OOXML Agile password spin count (100,000 iterations).
pub const DEFAULT_AGILE_SPIN_COUNT: u32 = 100_000;
/// Default random salt length in bytes (16 bytes / 128 bits).
pub const DEFAULT_AGILE_SALT_LEN: usize = 16;
/// Upper bound on `cryptSpinCount` accepted during password verification to prevent CPU DoS.
const MAX_VERIFY_SPIN_COUNT: u32 = 2_000_000;

/// Generated OOXML Agile password hash parameters for `<w:documentProtection>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgilePasswordHash {
    /// OOXML `cryptAlgorithmSid` value (e.g. `14` for SHA-512).
    pub crypt_algorithm_sid: u32,
    /// OOXML `cryptSpinCount` iteration count (e.g. `100_000`).
    pub crypt_spin_count: u32,
    /// Base64-encoded final password digest (`w:hash`).
    pub hash_b64: String,
    /// Base64-encoded random salt (`w:salt`).
    pub salt_b64: String,
}

/// Stored `<w:documentProtection>` hash attributes parsed from `word/settings.xml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentProtectionHash {
    /// Parsed `w:cryptAlgorithmSid`, if present.
    pub crypt_algorithm_sid: Option<u32>,
    /// Parsed `w:cryptSpinCount`, if present.
    pub crypt_spin_count: Option<u32>,
    /// Raw Base64 `w:hash` attribute, if present.
    pub hash_b64: Option<String>,
    /// Raw Base64 `w:salt` attribute, if present.
    pub salt_b64: Option<String>,
}

const SHA512_K: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];

const SHA512_IV: [u64; 8] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
];

const SHA384_IV: [u64; 8] = [
    0xcbbb9d5dc1059ed8,
    0x629a292a367cd507,
    0x9159015a3070dd17,
    0x152fecd8f70e5939,
    0x67332667ffc00b31,
    0x8eb44a8768581511,
    0xdb0c2e0d64f98fa7,
    0x47b5481dbefa4fa4,
];

fn sha512_compress(state: &mut [u64; 8], block: &[u8; 128]) {
    let mut w = [0u64; 80];
    let (word_chunks, _) = block.as_chunks::<8>();
    for (slot, bytes) in w[..16].iter_mut().zip(word_chunks.iter()) {
        *slot = u64::from_be_bytes(*bytes);
    }
    for t in 16..80 {
        let s0 = w[t - 15].rotate_right(1) ^ w[t - 15].rotate_right(8) ^ (w[t - 15] >> 7);
        let s1 = w[t - 2].rotate_right(19) ^ w[t - 2].rotate_right(61) ^ (w[t - 2] >> 6);
        w[t] = w[t - 16]
            .wrapping_add(s0)
            .wrapping_add(w[t - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for t in 0..80 {
        let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA512_K[t])
            .wrapping_add(w[t]);
        let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        h = g;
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
    state[7] = state[7].wrapping_add(h);
}

fn sha512_family_finalize(mut state: [u64; 8], parts: &[&[u8]]) -> [u64; 8] {
    let mut buf = [0u8; 128];
    let mut buf_len = 0usize;
    let mut total_bytes: u128 = 0;

    for &part in parts {
        total_bytes = total_bytes.wrapping_add(part.len() as u128);
        let mut data = part;
        if buf_len > 0 {
            let take = (128 - buf_len).min(data.len());
            buf[buf_len..buf_len + take].copy_from_slice(&data[..take]);
            buf_len += take;
            data = &data[take..];
            if buf_len == 128 {
                sha512_compress(&mut state, &buf);
                buf_len = 0;
            }
        }
        let (full_blocks, rem) = data.as_chunks::<128>();
        for block in full_blocks {
            sha512_compress(&mut state, block);
        }
        if !rem.is_empty() {
            buf[..rem.len()].copy_from_slice(rem);
            buf_len = rem.len();
        }
    }

    let mut tail = [0u8; 256];
    tail[..buf_len].copy_from_slice(&buf[..buf_len]);
    tail[buf_len] = 0x80;

    let pad_len = if buf_len + 1 + 16 <= 128 { 128 } else { 256 };
    let bit_len = total_bytes.wrapping_mul(8);
    tail[pad_len - 16..pad_len].copy_from_slice(&bit_len.to_be_bytes());

    let (tail_blocks, _) = tail[..pad_len].as_chunks::<128>();
    for block in tail_blocks {
        sha512_compress(&mut state, block);
    }

    state
}

/// Computes the 64-byte FIPS 180-4 SHA-512 digest of `parts` concatenated in order.
pub fn sha512_parts(parts: &[&[u8]]) -> [u8; 64] {
    let state = sha512_family_finalize(SHA512_IV, parts);
    let mut out = [0u8; 64];
    for (slot, word) in out.as_chunks_mut::<8>().0.iter_mut().zip(state.iter()) {
        *slot = word.to_be_bytes();
    }
    out
}

/// Computes the 48-byte FIPS 180-4 SHA-384 digest of `parts` concatenated in order.
pub fn sha384_parts(parts: &[&[u8]]) -> [u8; 48] {
    let state = sha512_family_finalize(SHA384_IV, parts);
    let mut out = [0u8; 48];
    for (slot, word) in out.as_chunks_mut::<8>().0.iter_mut().zip(state[..6].iter()) {
        *slot = word.to_be_bytes();
    }
    out
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes `input` using standard RFC 4648 Base64 with `=` padding.
pub fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rem) = input.as_chunks::<3>();
    for &[b0, b1, b2] in chunks {
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(B64_TABLE[(n & 0x3F) as usize] as char);
    }
    match *rem {
        [b0] => {
            let n = (b0 as u32) << 16;
            out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [b0, b1] => {
            let n = ((b0 as u32) << 16) | ((b1 as u32) << 8);
            out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

fn decode_b64_nibble(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decodes standard RFC 4648 Base64 (ignoring ASCII whitespace).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let cleaned: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !cleaned.len().is_multiple_of(4) {
        return Err("invalid Base64 length".to_string());
    }
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3);
    let (chunks, _) = cleaned.as_chunks::<4>();
    for (idx, &[c0, c1, c2, c3]) in chunks.iter().enumerate() {
        let is_last = idx + 1 == chunks.len();
        let a = decode_b64_nibble(c0).ok_or_else(|| "invalid Base64 character".to_string())?;
        let b = decode_b64_nibble(c1).ok_or_else(|| "invalid Base64 character".to_string())?;
        out.push((a << 2) | (b >> 4));
        if c2 == b'=' {
            if c3 != b'=' || !is_last {
                return Err("invalid Base64 padding".to_string());
            }
            break;
        }
        let c = decode_b64_nibble(c2).ok_or_else(|| "invalid Base64 character".to_string())?;
        out.push((b << 4) | (c >> 2));
        if c3 == b'=' {
            if !is_last {
                return Err("invalid Base64 padding".to_string());
            }
            break;
        }
        let d = decode_b64_nibble(c3).ok_or_else(|| "invalid Base64 character".to_string())?;
        out.push((c << 6) | d);
    }
    Ok(out)
}

/// Fills `dest` with cryptographically secure random bytes from the operating system.
pub fn fill_os_random(dest: &mut [u8]) -> Result<(), String> {
    if dest.is_empty() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut f = std::fs::File::open("/dev/urandom")
            .map_err(|e| format!("failed to open /dev/urandom: {e}"))?;
        f.read_exact(dest)
            .map_err(|e| format!("failed to read OS random bytes: {e}"))
    }
    #[cfg(windows)]
    {
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        #[link(name = "bcrypt")]
        unsafe extern "system" {
            fn BCryptGenRandom(
                h_algorithm: *mut core::ffi::c_void,
                pb_buffer: *mut u8,
                cb_buffer: u32,
                dw_flags: u32,
            ) -> i32;
        }
        let len = u32::try_from(dest.len())
            .map_err(|_| "random buffer size exceeds u32::MAX".to_string())?;
        // SAFETY: `dest.as_mut_ptr()` is valid for `len` writable bytes and `h_algorithm` is
        // allowed to be null when `BCRYPT_USE_SYSTEM_PREFERRED_RNG` is passed.
        let status = unsafe {
            BCryptGenRandom(
                core::ptr::null_mut(),
                dest.as_mut_ptr(),
                len,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(format!(
                "BCryptGenRandom failed with NTSTATUS 0x{:08X}",
                status as u32
            ))
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err("OS random byte generation is not supported on this platform".to_string())
    }
}

/// Computes the OOXML `<w:documentProtection>` Agile password digest (ECMA-376 Part 1 §17.15.1.29):
/// `H_0 = Hash(salt || UTF16LE(password))`, then for `i in 0..spin_count`: `H = Hash(H || LE32(i))`.
pub fn compute_agile_protection_hash(
    password: &str,
    salt: &[u8],
    spin_count: u32,
    alg_sid: u32,
) -> Result<Vec<u8>, String> {
    let mut pw_utf16le = Vec::with_capacity(password.len() * 2);
    for unit in password.encode_utf16() {
        pw_utf16le.extend_from_slice(&unit.to_le_bytes());
    }

    match alg_sid {
        CRYPT_ALG_SID_SHA512 => {
            let mut digest = sha512_parts(&[salt, &pw_utf16le]);
            for i in 0..spin_count {
                let iter_le = i.to_le_bytes();
                digest = sha512_parts(&[&digest, &iter_le]);
            }
            Ok(digest.to_vec())
        }
        CRYPT_ALG_SID_SHA384 => {
            let mut digest = sha384_parts(&[salt, &pw_utf16le]);
            for i in 0..spin_count {
                let iter_le = i.to_le_bytes();
                digest = sha384_parts(&[&digest, &iter_le]);
            }
            Ok(digest.to_vec())
        }
        other => Err(format!(
            "unsupported document protection hash algorithm SID '{other}' (supported: 14=SHA-512, 13=SHA-384); pass --force / force=true to clear without password verification"
        )),
    }
}

/// Generates a new OOXML Agile SHA-512 password hash with a 16-byte OS random salt and
/// 100,000 spin iterations.
pub fn generate_agile_password_hash(password: &str) -> Result<AgilePasswordHash, String> {
    if password.is_empty() {
        return Err(
            "password must not be empty; omit password to protect without a password".to_string(),
        );
    }
    let mut salt = [0u8; DEFAULT_AGILE_SALT_LEN];
    fill_os_random(&mut salt)?;
    let digest = compute_agile_protection_hash(
        password,
        &salt,
        DEFAULT_AGILE_SPIN_COUNT,
        CRYPT_ALG_SID_SHA512,
    )?;
    Ok(AgilePasswordHash {
        crypt_algorithm_sid: CRYPT_ALG_SID_SHA512,
        crypt_spin_count: DEFAULT_AGILE_SPIN_COUNT,
        hash_b64: encode_base64(&digest),
        salt_b64: encode_base64(&salt),
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Verifies `password` against stored `<w:documentProtection>` Agile hash parameters.
/// Never includes the raw password in returned error messages.
pub fn verify_agile_password_hash(
    password: &str,
    params: &DocumentProtectionHash,
) -> Result<bool, String> {
    let alg_sid = params.crypt_algorithm_sid.ok_or_else(|| {
        "document protection is missing cryptAlgorithmSid; pass --force / force=true to clear without verification"
            .to_string()
    })?;
    let spin_count = params.crypt_spin_count.ok_or_else(|| {
        "document protection is missing cryptSpinCount; pass --force / force=true to clear without verification"
            .to_string()
    })?;
    if spin_count > MAX_VERIFY_SPIN_COUNT {
        return Err(format!(
            "document protection cryptSpinCount ({spin_count}) exceeds safety limit ({MAX_VERIFY_SPIN_COUNT}); pass --force / force=true to clear"
        ));
    }
    let salt_b64 = params.salt_b64.as_deref().ok_or_else(|| {
        "document protection is missing salt attribute; pass --force / force=true to clear without verification"
            .to_string()
    })?;
    let hash_b64 = params.hash_b64.as_deref().ok_or_else(|| {
        "document protection is missing hash attribute; pass --force / force=true to clear without verification"
            .to_string()
    })?;

    let salt =
        decode_base64(salt_b64).map_err(|e| format!("invalid document protection salt: {e}"))?;
    let expected =
        decode_base64(hash_b64).map_err(|e| format!("invalid document protection hash: {e}"))?;
    let computed = compute_agile_protection_hash(password, &salt, spin_count, alg_sid)?;
    Ok(constant_time_eq(&computed, &expected))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_hex(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    #[test]
    fn sha512_matches_nist_fips_180_4_vectors() {
        assert_eq!(
            to_hex(&sha512_parts(&[b""])),
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
             47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
        );
        assert_eq!(
            to_hex(&sha512_parts(&[b"abc"])),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert_eq!(
            to_hex(&sha512_parts(&[
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmno",
                b"ijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
            ])),
            "8e959b75dae313da8cf4f72814fc143f8f7779c6eb9f7fa17299aeadb6889018\
             501d289e4900f7e4331b99dec4b5433ac7d329eeb6dd26545e96e55b874be909"
        );
    }

    #[test]
    fn sha384_matches_nist_fips_180_4_vector() {
        assert_eq!(
            to_hex(&sha384_parts(&[b"abc"])),
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed\
             8086072ba1e7cc2358baeca134c825a7"
        );
    }

    #[test]
    fn base64_round_trips_all_padding_lengths_and_rejects_malformed() {
        for input in [
            b"".as_slice(),
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            &[0u8, 1, 2, 253, 254, 255],
        ] {
            let encoded = encode_base64(input);
            let decoded = decode_base64(&encoded).unwrap();
            assert_eq!(decoded, input);
        }
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
        assert!(decode_base64("abc").is_err());
        assert!(decode_base64("ab!d").is_err());
        assert!(decode_base64("ab=d").is_err());
    }

    #[test]
    fn agile_password_hash_verifies_matching_and_rejects_wrong_password() {
        let generated = generate_agile_password_hash("Review-Secret-2027!").unwrap();
        assert_eq!(generated.crypt_algorithm_sid, 14);
        assert_eq!(generated.crypt_spin_count, 100_000);
        assert_eq!(decode_base64(&generated.salt_b64).unwrap().len(), 16);
        assert_eq!(decode_base64(&generated.hash_b64).unwrap().len(), 64);

        let params = DocumentProtectionHash {
            crypt_algorithm_sid: Some(generated.crypt_algorithm_sid),
            crypt_spin_count: Some(generated.crypt_spin_count),
            hash_b64: Some(generated.hash_b64.clone()),
            salt_b64: Some(generated.salt_b64.clone()),
        };
        assert!(verify_agile_password_hash("Review-Secret-2027!", &params).unwrap());
        assert!(!verify_agile_password_hash("wrong-password", &params).unwrap());
        assert!(!verify_agile_password_hash("review-secret-2027!", &params).unwrap());

        // Distinct random salts across invocations
        let second = generate_agile_password_hash("Review-Secret-2027!").unwrap();
        assert_ne!(generated.salt_b64, second.salt_b64);
        assert_ne!(generated.hash_b64, second.hash_b64);
    }

    #[test]
    fn agile_password_hash_supports_non_ascii_utf16le_and_rejects_empty() {
        assert!(generate_agile_password_hash("").is_err());
        let salt = [0x11u8; 16];
        let digest =
            compute_agile_protection_hash("密码-αβγ", &salt, 10, CRYPT_ALG_SID_SHA512).unwrap();
        let params = DocumentProtectionHash {
            crypt_algorithm_sid: Some(CRYPT_ALG_SID_SHA512),
            crypt_spin_count: Some(10),
            hash_b64: Some(encode_base64(&digest)),
            salt_b64: Some(encode_base64(&salt)),
        };
        assert!(verify_agile_password_hash("密码-αβγ", &params).unwrap());
        assert!(!verify_agile_password_hash("密码-αβδ", &params).unwrap());
    }

    #[test]
    fn verify_agile_password_hash_rejects_excessive_spin_count() {
        let params = DocumentProtectionHash {
            crypt_algorithm_sid: Some(CRYPT_ALG_SID_SHA512),
            crypt_spin_count: Some(MAX_VERIFY_SPIN_COUNT + 1),
            hash_b64: Some(encode_base64(&[0u8; 64])),
            salt_b64: Some(encode_base64(&[0u8; 16])),
        };
        let err = verify_agile_password_hash("any-password", &params).unwrap_err();
        assert!(err.contains("exceeds safety limit"));
        assert!(!err.contains("any-password"));
    }
}
