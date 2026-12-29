use std::io::{Cursor, Read, Write};

use wordx_pkg::{DocxPackage, PkgError, resolve_rel_target_checked};
use zip::write::{FullFileOptions, SimpleFileOptions};
use zip::{CompressionMethod, System, ZipArchive, ZipWriter};

const EMPTY_ZIP_EOCD: [u8; 22] = [
    0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

fn new_test_zip_writer() -> ZipWriter<Cursor<Vec<u8>>> {
    ZipWriter::new_append(Cursor::new(EMPTY_ZIP_EOCD.to_vec())).unwrap()
}

fn build_sample_docx_bytes(extra_entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
    let mut w = new_test_zip_writer();
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    w.start_file("word/document.xml", deflated).unwrap();
    w.write_all(b"<w:document><w:body><w:p/></w:body></w:document>")
        .unwrap();

    for (name, data, method) in extra_entries {
        let opts = SimpleFileOptions::default().compression_method(*method);
        w.start_file(*name, opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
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
fn directory_entries_excluded_and_preserved_on_save() {
    // Directory entries (word/media/) must be excluded from part_names(), part_sizes(),
    // has_part(), and consistent with part_size() / read_part_prefixes_batch().
    let mut w = new_test_zip_writer();
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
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
    let zip_bytes = w.finish().unwrap().into_inner();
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
fn leading_slash_normalization_shadowing_and_backslash_dir_mode() {
    // 1. Single leading-slash entry (/word/styles.xml) must be normalized on save.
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
    let mut w = new_test_zip_writer();
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    w.start_file("/word/document.xml", deflated).unwrap();
    w.write_all(b"<w:document>SHADOW</w:document>").unwrap();
    w.start_file("word/document.xml", deflated).unwrap();
    w.write_all(b"<w:document>VALID</w:document>").unwrap();
    w.add_directory(
        r"sub\",
        SimpleFileOptions::default()
            .system(System::Unix)
            .unix_permissions(0o755),
    )
    .unwrap();
    w.add_directory(
        r"priv\",
        SimpleFileOptions::default()
            .system(System::Unix)
            .unix_permissions(0o700),
    )
    .unwrap();
    let pkg_shadow = DocxPackage::from_bytes(w.finish().unwrap().into_inner()).unwrap();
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
    {
        let sub_dir = ar_shadow.by_name("sub/").unwrap();
        assert!(sub_dir.is_dir());
        assert_eq!(sub_dir.unix_mode(), Some(0o040_755));
    }
    {
        let priv_dir = ar_shadow.by_name("priv/").unwrap();
        assert!(priv_dir.is_dir());
        assert_eq!(priv_dir.unix_mode(), Some(0o040_700));
    }
}

#[test]
fn sfx_zip64_offset_and_unicode_path_0x7075() {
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

    let mut w = new_test_zip_writer();
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    w.start_file("word/document.xml", stored).unwrap();
    w.write_all(b"<w:document><w:body/></w:document>").unwrap();
    w.start_file("word/dup.txt", stored).unwrap();
    w.write_all(b"d1").unwrap();
    w.start_file("word/duq.txt", stored).unwrap();
    w.write_all(b"d2").unwrap();
    let mut opts_a = FullFileOptions::default().compression_method(CompressionMethod::Stored);
    opts_a
        .add_extra_field(0x7075, extra_a.into_boxed_slice(), false)
        .unwrap();
    w.start_file("word/media/f1.png", opts_a).unwrap();
    w.write_all(b"img1").unwrap();
    let mut opts_b = FullFileOptions::default().compression_method(CompressionMethod::Stored);
    opts_b
        .add_extra_field(0x7075, extra_b.into_boxed_slice(), false)
        .unwrap();
    w.start_file("word/media/f2.png", opts_b).unwrap();
    w.write_all(b"img2").unwrap();
    let mut raw_0x7075 = w.finish().unwrap().into_inner();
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
    let mut w_cp437 = new_test_zip_writer();
    w_cp437.start_file("word/document.xml", stored).unwrap();
    w_cp437
        .write_all(b"<w:document><w:body/></w:document>")
        .unwrap();
    w_cp437.start_file("word/dup.txt", stored).unwrap();
    w_cp437.write_all(b"d1").unwrap();
    w_cp437.start_file("word/duq.txt", stored).unwrap();
    w_cp437.write_all(b"d2").unwrap();
    w_cp437.start_file("word/media/caf_.png", stored).unwrap();
    w_cp437.write_all(b"img").unwrap();
    w_cp437.start_file("word/media/cag_.png", stored).unwrap();
    w_cp437.write_all(b"img").unwrap();
    let mut raw_cp437 = w_cp437.finish().unwrap().into_inner();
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
fn encrypted_auxiliary_entry_allows_part_size_and_part_sizes() {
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
fn ole2_check_distinguishes_encrypted_package_from_legacy_doc() {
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
fn resolve_rel_target_checked_accepts_valid_dot_segments() {
    assert_eq!(
        resolve_rel_target_checked("word/_rels/document.xml.rels", "./media/image1.png").unwrap(),
        "word/media/image1.png"
    );
    assert_eq!(
        resolve_rel_target_checked("word/_rels/document.xml.rels", "media/./image1.png").unwrap(),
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
fn slashless_dir_entry_does_not_shadow_modified_part() {
    let mut w = new_test_zip_writer();
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    w.start_file("word/document.xml", deflated).unwrap();
    w.write_all(b"<w:document><w:body/></w:document>").unwrap();
    // Create a directory entry without trailing slash using Unix directory mode 0o040755 + DOS dir attr.
    let dir_opts = SimpleFileOptions::default()
        .system(System::Unix)
        .external_attributes((0o040_755 << 16) | 0x10);
    w.start_file("sub", dir_opts).unwrap();
    let mut pkg = DocxPackage::from_bytes(w.finish().unwrap().into_inner()).unwrap();
    assert!(!pkg.has_part("sub"));
    assert!(!pkg.part_names().iter().any(|n| n == "sub"));
    pkg.set_part_bytes("sub", b"file-payload".to_vec());
    assert!(pkg.has_part("sub"));
    let (saved, _, _) = pkg.save_to_bytes().unwrap();
    let reopened = DocxPackage::from_bytes(saved).unwrap();
    assert_eq!(reopened.read_part_bytes("sub").unwrap(), b"file-payload");
    assert!(reopened.duplicate_zip_entries().is_empty());
}

#[test]
#[ignore = "manual performance benchmark; run with cargo test --release -p wordx-pkg -- --ignored --nocapture"]
fn bench_multipart_media_package_lifecycle() {
    use std::time::Instant;
    use wordx_pkg::SaveOptions;

    let tmp_dir = std::env::temp_dir().join(format!("wordx_pkg_bench_{}", std::process::id()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let docx_path = tmp_dir.join("synthetic_200part_20mib.docx");

    // Build synthetic 200-part, 20 MiB media .docx (1 document.xml + 179 XML parts + 20 x 1 MiB media).
    {
        let file = std::fs::File::create(&docx_path).unwrap();
        let buf = std::io::BufWriter::with_capacity(64 * 1024, file);
        #[expect(
            clippy::disallowed_methods,
            reason = "manual benchmark fixture builds a 200-part .docx on disk"
        )]
        let mut w = ZipWriter::new(buf);
        let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

        w.start_file("word/document.xml", deflated).unwrap();
        w.write_all(b"<w:document><w:body><w:p><w:r><w:t>Benchmark body</w:t></w:r></w:p></w:body></w:document>")
            .unwrap();

        for i in 1..=179 {
            let name = format!("word/part{i:03}.xml");
            let xml =
                format!("<w:part id=\"{i}\"><w:t>Synthetic XML part payload {i}</w:t></w:part>");
            w.start_file(name, deflated).unwrap();
            w.write_all(xml.as_bytes()).unwrap();
        }

        let mut media_blob = vec![0u8; 1024 * 1024];
        for (idx, b) in media_blob.iter_mut().enumerate() {
            *b = (idx.wrapping_mul(31) & 0xFF) as u8;
        }
        for i in 1..=20 {
            let name = format!("word/media/image{i:02}.png");
            media_blob[0] = i as u8;
            w.start_file(name, stored).unwrap();
            w.write_all(&media_blob).unwrap();
        }
        w.finish().unwrap();
    }

    let xml_parts: Vec<String> = std::iter::once("word/document.xml".to_string())
        .chain((1..=179).map(|i| format!("word/part{i:03}.xml")))
        .collect();
    let all_parts: Vec<String> = xml_parts
        .iter()
        .cloned()
        .chain((1..=20).map(|i| format!("word/media/image{i:02}.png")))
        .collect();

    // Warmup
    {
        let pkg = DocxPackage::open(&docx_path).unwrap();
        let _ = pkg.read_part_string("word/document.xml").unwrap();
    }

    // 1. Multi-part reads (180 XML parts)
    let read_iters = 10u32;
    let t0 = Instant::now();
    for _ in 0..read_iters {
        let pkg = DocxPackage::open(&docx_path).unwrap();
        let mut total_len = 0usize;
        for name in &xml_parts {
            total_len += pkg.read_part_string(name).unwrap().len();
        }
        assert!(total_len > 0);
    }
    let read_elapsed = t0.elapsed() / read_iters;

    // 2. part_size loop (200 parts)
    let size_iters = 10u32;
    let t1 = Instant::now();
    for _ in 0..size_iters {
        let pkg = DocxPackage::open(&docx_path).unwrap();
        let mut total_bytes = 0u64;
        for name in &all_parts {
            total_bytes += pkg.part_size(name).unwrap();
        }
        assert!(total_bytes > 20 * 1024 * 1024);
    }
    let size_elapsed = t1.elapsed() / size_iters;

    // 3. In-place save_atomic (modify word/document.xml and save in-place)
    let save_iters = 5u32;
    let t2 = Instant::now();
    for iter in 0..save_iters {
        let mut pkg = DocxPackage::open(&docx_path).unwrap();
        let updated = format!(
            "<w:document><w:body><w:p><w:r><w:t>Benchmark body iter {iter}</w:t></w:r></w:p></w:body></w:document>"
        );
        pkg.set_part_string("word/document.xml", &updated);
        let rep = pkg
            .save_atomic(
                &docx_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        assert_eq!(rep.raw_copied_entries, 199);
        assert_eq!(rep.rewritten_entries, 1);
    }
    let save_elapsed = t2.elapsed() / save_iters;

    eprintln!(
        "BENCH_RESULT multi_part_read_180={:.3}ms part_size_loop_200={:.3}ms save_atomic_inplace_20mib={:.3}ms",
        read_elapsed.as_secs_f64() * 1000.0,
        size_elapsed.as_secs_f64() * 1000.0,
        save_elapsed.as_secs_f64() * 1000.0,
    );

    let _ = std::fs::remove_file(&docx_path);
    let _ = std::fs::remove_dir(&tmp_dir);
}
